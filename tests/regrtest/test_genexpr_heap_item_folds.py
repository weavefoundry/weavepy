"""`all()` and `any()` over a generator that yields strings, containers
and plain instances, and `sum(lists, start)` over one that yields lists,
take those items in place: every answer, the item that decides, the
items left unconsumed, errors, and classes that change under a warm loop
match the item-by-item protocol."""

import unittest

N = 1500


class Plain:
    def __init__(self, v):
        self.v = v

    @property
    def val(self):
        return self.v


class Falsy:
    def __init__(self, v):
        self.v = v

    def __bool__(self):
        return bool(self.v)


class Sized:
    def __init__(self, n):
        self.n = n

    def __len__(self):
        return self.n


class Words(list):
    pass


def consumed(make, fn):
    """`fn` over a generator of `make()`'s items, and how many it took."""
    items = make()
    it = iter(items)
    taken = [0]

    def gen():
        for x in it:
            taken[0] += 1
            yield x

    return fn(gen()), taken[0]


class TruthFolds(unittest.TestCase):
    def test_strings(self):
        strs = ["a%d" % i for i in range(10)]
        objs = [Plain(s) for s in strs]
        for _ in range(N):
            self.assertTrue(all(x for x in strs))
            self.assertTrue(all(o.v for o in objs))
            self.assertTrue(all(o.val for o in objs))
            self.assertTrue(any(o.v for o in objs))
            self.assertFalse(any(o.v[:0] for o in objs))
            self.assertFalse(all(o.v[:0] for o in objs))
        objs[6].v = ""
        for _ in range(N):
            self.assertFalse(all(o.v for o in objs))
            self.assertTrue(any(o.v for o in objs))
        self.assertEqual(consumed(lambda: [o.v for o in objs], all), (False, 7))
        self.assertEqual(consumed(lambda: [o.v for o in objs], any), (True, 1))
        self.assertEqual(consumed(lambda: ["", "", "x", ""], any), (True, 3))
        self.assertEqual(consumed(lambda: ["", ""], any), (False, 2))
        self.assertEqual(consumed(lambda: ["x", "y"], all), (True, 2))

    def test_containers(self):
        full = [(1,), [1], {1: 2}, {1}, frozenset([1]), b"x", "s"]
        empty = [(), [], {}, set(), frozenset(), b"", ""]
        for _ in range(N):
            self.assertTrue(all(x for x in full))
            self.assertFalse(any(x for x in empty))
            self.assertFalse(all(x for x in empty))
            self.assertTrue(any(x for x in full))
        for i, e in enumerate(empty):
            mixed = full[:i] + [e] + full[i:]
            self.assertEqual(consumed(lambda: list(mixed), all), (False, i + 1))
            mixed = empty[:i] + [full[i]] + empty[i:]
            self.assertEqual(consumed(lambda: list(mixed), any), (True, i + 1))

    def test_containers_change_between_scans(self):
        rows = [[1], [2], [3]]
        for _ in range(N):
            self.assertTrue(all(r for r in rows))
        rows[1].clear()
        self.assertFalse(all(r for r in rows))
        self.assertEqual(consumed(lambda: rows, all), (False, 2))
        rows[1].append(0)
        self.assertTrue(all(r for r in rows))

    def test_fresh_items(self):
        # (Items nothing else holds go back to the consumer.)
        for _ in range(N):
            self.assertTrue(all([i] for i in range(5)))
            self.assertTrue(all((i,) for i in range(5)))
            self.assertFalse(any([] for i in range(5)))
            self.assertTrue(all(Plain(i) for i in range(5)))
            self.assertTrue(all(str(i) for i in range(5)))
            self.assertFalse(all("x" * i for i in range(5)))

    def test_instances(self):
        plain = [Plain(i) for i in range(8)]
        falsy = [Falsy(1) for _ in range(8)]
        sized = [Sized(2) for _ in range(8)]
        words = [Words(["w"]) for _ in range(8)]
        for _ in range(N):
            self.assertTrue(all(p for p in plain))
            self.assertTrue(all(f for f in falsy))
            self.assertTrue(all(s for s in sized))
            self.assertTrue(all(w for w in words))
            self.assertFalse(any(not p for p in plain))
        falsy[5].v = 0
        sized[3].n = 0
        words[2].clear()
        self.assertEqual(consumed(lambda: falsy, all), (False, 6))
        self.assertEqual(consumed(lambda: sized, all), (False, 4))
        self.assertEqual(consumed(lambda: words, all), (False, 3))
        self.assertEqual(consumed(lambda: plain, all), (True, 8))
        self.assertEqual(consumed(lambda: plain, any), (True, 1))

    def test_class_gains_and_loses_truth_methods(self):
        class Thing:
            def __init__(self, v):
                self.v = v

        things = [Thing(i) for i in range(6)]

        def scan():
            return all(t for t in things), any(t for t in things)

        for _ in range(N):
            self.assertEqual(scan(), (True, True))
        Thing.__bool__ = lambda self: self.v != 3
        for _ in range(N):
            self.assertEqual(scan(), (False, True))
        del Thing.__bool__
        self.assertEqual(scan(), (True, True))
        Thing.__len__ = lambda self: 0
        for _ in range(N):
            self.assertEqual(scan(), (False, False))
        del Thing.__len__
        self.assertEqual(scan(), (True, True))

        class Base:
            pass

        class Derived(Base):
            pass

        ds = [Derived() for _ in range(4)]
        for _ in range(N):
            self.assertTrue(all(d for d in ds))
        Base.__bool__ = lambda self: False
        self.assertFalse(any(d for d in ds))
        del Base.__bool__
        self.assertTrue(all(d for d in ds))

    def test_truth_that_raises(self):
        class Bad:
            def __bool__(self):
                raise ValueError("no truth")

        items = ["a", "b", Bad(), "c"]
        for _ in range(20):
            with self.assertRaises(ValueError):
                all(x for x in items)
        self.assertTrue(any(x for x in items))

    def test_generator_raises_after_folded_items(self):
        def gen(items):
            for x in items:
                yield x
            raise KeyError("end")

        for _ in range(20):
            with self.assertRaises(KeyError):
                all(gen(["a", "b", (1,)]))
            self.assertFalse(all(gen(["a", "", "b"])))

    def test_finalizers_run_in_order(self):
        log = []

        class Temp:
            def __init__(self, i):
                self.i = i

            def __del__(self):
                log.append(self.i)

        def gen(n):
            for i in range(n):
                yield Temp(i)
                log.append(("after", i))

        self.assertTrue(all(gen(4)))
        self.assertEqual(
            log, [0, ("after", 0), 1, ("after", 1), 2, ("after", 2), 3, ("after", 3)]
        )

    def test_nested_scans(self):
        class Node(list):
            leaf_ok = "yes"

            @property
            def ok(self):
                return all(part.ok for part in self)

        class Leaf:
            def __init__(self, ok):
                self.ok = ok

        tree = Node([Node([Leaf("a"), Leaf("b")]), Node([Leaf("c")]), Leaf("d")])
        for _ in range(N):
            self.assertTrue(tree.ok)
        tree[1][0].ok = ""
        self.assertFalse(tree.ok)


class ListSumFolds(unittest.TestCase):
    def test_shared_lists(self):
        rows = [[i, str(i)] for i in range(6)]
        want = [x for r in rows for x in r]
        for _ in range(N):
            start = []
            out = sum((r for r in rows), start)
            self.assertEqual(out, want)
            self.assertEqual(start, [])
            self.assertIsNot(out, start)
        self.assertEqual(rows, [[i, str(i)] for i in range(6)])

    def test_fresh_lists(self):
        for _ in range(N):
            self.assertEqual(sum(([i, [i]] for i in range(4)), []), [0, [0], 1, [1], 2, [2], 3, [3]])
            self.assertEqual(sum((list("ab") for _ in range(3)), ["s"]), ["s"] + list("ab") * 3)

    def test_attribute_lists(self):
        class Part:
            def __init__(self, i):
                self.defects = ["d%d" % i]

            @property
            def all_defects(self):
                return list(self.defects)

        parts = [Part(i) for i in range(5)]
        want = ["d%d" % i for i in range(5)]
        for _ in range(N):
            self.assertEqual(sum((p.defects for p in parts), []), want)
            self.assertEqual(sum((p.all_defects for p in parts), []), want)
        self.assertEqual([p.defects for p in parts], [[w] for w in want])

    def test_the_start_list_as_an_item(self):
        s = [1, 2]
        for _ in range(20):
            self.assertEqual(sum((s for _ in range(3)), s), [1, 2] * 4)
        self.assertEqual(s, [1, 2])
        row = ["r"]
        self.assertEqual(sum((row for _ in range(4)), []), ["r"] * 4)

    def test_other_items(self):
        class Rows(list):
            pass

        for _ in range(20):
            out = sum((x for x in [[1], Rows([2]), [3], Rows([4])]), [])
            self.assertEqual(out, [1, 2, 3, 4])
            self.assertIs(type(out), list)
            with self.assertRaises(TypeError):
                sum((x for x in [[1], [2], (3,), [4]]), [])
            with self.assertRaises(TypeError):
                sum((x for x in [[1], [2], 3]), [])

    def test_radd_takes_over(self):
        class Tail:
            def __radd__(self, other):
                return ("tail", list(other))

        for _ in range(20):
            self.assertEqual(sum((x for x in [[1], [2], Tail()]), []), ("tail", [1, 2]))

    def test_generator_raises_part_way(self):
        def gen():
            yield [1]
            yield [2]
            yield [3]
            raise KeyError("stop")

        for _ in range(20):
            with self.assertRaises(KeyError):
                sum(gen(), [])

    def test_items_released(self):
        log = []

        class Temp:
            def __init__(self, i):
                self.i = i

            def __del__(self):
                log.append(self.i)

        def gen(n):
            for i in range(n):
                yield [Temp(i)]

        out = sum(gen(4), [])
        self.assertEqual(log, [])
        self.assertEqual([t.i for t in out], [0, 1, 2, 3])
        del out
        self.assertEqual(sorted(log), [0, 1, 2, 3])

    def test_nested_sums(self):
        class Node(list):
            def __init__(self, *a):
                super().__init__(*a)
                self.defects = ["n"]

            @property
            def all_defects(self):
                return sum((x.all_defects for x in self), self.defects)

        class Leaf:
            def __init__(self, d):
                self.all_defects = [d]

        tree = Node([Node([Leaf("a"), Leaf("b")]), Node([Leaf("c")]), Leaf("d")])
        for _ in range(N):
            self.assertEqual(tree.all_defects, ["n", "n", "a", "b", "n", "c", "d"])
        self.assertEqual(tree.defects, ["n"])
        self.assertEqual(tree[0].defects, ["n"])


if __name__ == "__main__":
    unittest.main()
