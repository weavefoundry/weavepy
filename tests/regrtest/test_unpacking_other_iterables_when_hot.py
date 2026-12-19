"""`a, b = x` for the iterables that aren't a tuple or a list, once the
code is hot: strings, bytes, ranges, sets, dicts and their views, and
iterators (cursors, `reversed`, `map`, `zip`, `enumerate`, generators)
give the items a first unpacking gives; a wrong length raises the same
`ValueError`, an iterator is left where the failed unpacking left it,
a callback that raises partway raises once and at the right item, and
what a temporary source held dies with it. Literals built in a loop
are distinct objects each time around."""
import unittest

SIZES = (2, 300, 20000)
LOG = []


class Noted:
    def __init__(self, name):
        self.name = name

    def __del__(self):
        LOG.append(self.name)


def hot(test, body, expected):
    """`body(i)` gives `expected(i)` at every size."""
    for n in SIZES:
        for i in range(n):
            got = body(i)
            if got != expected(i):
                test.assertEqual(got, expected(i), (n, i))


class Sequences(unittest.TestCase):
    def test_strings(self):
        def body(i):
            a, b, c = "abc"
            (d,) = "z"
            e, f = "hé"
            return a, b, c, d, e, f

        hot(self, body, lambda i: ("a", "b", "c", "z", "h", "é"))

    def test_string_of_another_length_each_time(self):
        words = ("ab", "cd", "éè", "xy")

        def body(i):
            a, b = words[i & 3]
            return a + b

        hot(self, body, lambda i: words[i & 3])

    def test_bytes_and_bytearrays(self):
        ba = bytearray(b"xyz")

        def body(i):
            a, b, c = b"abc"
            d, e, f = ba
            return a, b, c, d, e, f

        hot(self, body, lambda i: (97, 98, 99, 120, 121, 122))

    def test_ranges(self):
        def body(i):
            a, b, c = range(3)
            d, e = range(i, i + 4, 2)
            f, g, h = range(10, 1, -4)
            return a, b, c, d, e, f, g, h

        hot(self, body, lambda i: (0, 1, 2, i, i + 2, 10, 6, 2))

    def test_nested_tuples(self):
        t = ((1, 2), (3, (4, 5)))

        def body(i):
            (a, b), (c, (d, e)) = t
            (f, g), h = (i, i + 1), i + 2
            return a, b, c, d, e, f, g, h

        hot(self, body, lambda i: (1, 2, 3, 4, 5, i, i + 1, i + 2))

    def test_one_site_several_kinds(self):
        sources = ((1, 2), [3, 4], "ab", b"ab", range(2), {"k": 1, "j": 2})
        expected = ((1, 2), (3, 4), ("a", "b"), (97, 98), (0, 1), ("k", "j"))

        def body(i):
            a, b = sources[i % 6]
            return a, b

        hot(self, body, lambda i: expected[i % 6])


class Lists(unittest.TestCase):
    def test_fresh_lists_give_their_items(self):
        for n in SIZES:
            for i in range(n):
                del LOG[:]
                a, b = [Noted("x"), Noted("y")]
                self.assertEqual((a.name, b.name, LOG), ("x", "y", []))
                a, b = "k=v".split("=")
                self.assertEqual((a, b, LOG), ("k", "v", ["x", "y"]))
                a, b, c = [Noted("p"), i, Noted("q")]
                del a
                self.assertEqual((b, LOG), (i, ["x", "y", "p"]))
                del c
                self.assertEqual(LOG, ["x", "y", "p", "q"])

    def test_shared_lists_keep_their_items(self):
        del LOG[:]
        row = [Noted("p"), Noted("q")]
        both = [row, row]
        for n in SIZES:
            for i in range(n):
                a, b = row
                c, d = both[i & 1]
                self.assertIs(a, row[0])
                self.assertIs(b, row[1])
                self.assertIs(c, row[0])
                self.assertIs(d, row[1])
        del a, b, c, d
        self.assertEqual((len(row), LOG), (2, []))
        del both, row
        self.assertEqual(sorted(LOG), ["p", "q"])

    def test_loops_over_rows_of_lists(self):
        rows = [[i, str(i)] for i in range(4)] + [(9, "9")]
        for n in SIZES:
            total = 0
            for _ in range(n // 4 + 1):
                for a, b in rows:
                    total += a
                    if b != str(a):
                        self.fail((a, b))
            self.assertEqual(total, 15 * (n // 4 + 1))

    def test_loop_rows_that_change(self):
        for n in SIZES:
            rows = [[i, Noted(str(i))] for i in range(8)]
            seen = []
            for k in range(n // 8 + 1):
                for a, b in rows:
                    if a == 3 and len(rows) < 12:
                        rows.append([len(rows), b])
                    seen.append(b.name)
                rows[k % 8][0] += 0
            self.assertEqual(seen[:8], [str(i) for i in range(8)])
            self.assertEqual(len(rows), min(12, 8 + n // 8 + 1))
        rows = [[1, 2], [3], [4, 5]]
        got = []
        with self.assertRaises(ValueError) as cm:
            for _ in range(400):
                for a, b in rows:
                    got.append(a)
        self.assertEqual(str(cm.exception), "not enough values to unpack (expected 2, got 1)")
        self.assertEqual(got, [1])
        rows = [[1, 2]] * 300 + [[1, 2, 3]]
        with self.assertRaises(ValueError) as cm:
            for a, b in rows:
                pass
        self.assertEqual(str(cm.exception), "too many values to unpack (expected 2, got 3)")


class Containers(unittest.TestCase):
    def test_dicts_and_views(self):
        d = {"a": 1, "b": 2}

        def body(i):
            k1, k2 = d
            k3, k4 = d.keys()
            v1, v2 = d.values()
            (k5, v5), (k6, v6) = d.items()
            return k1, k2, k3, k4, v1, v2, k5, v5, k6, v6

        hot(self, body, lambda i: ("a", "b", "a", "b", 1, 2, "a", 1, "b", 2))

    def test_dict_that_changes(self):
        for n in SIZES:
            d = {}
            for i in range(n):
                d[i] = i * 2
                d[i + 1] = i * 3
                a, b = d
                (k1, v1), (k2, v2) = d.items()
                del d[i]
                (c,) = d
                (v,) = d.values()
                del d[i + 1]
                self.assertEqual(
                    (a, b, k1, v1, k2, v2, c, v),
                    (i, i + 1, i, i * 2, i + 1, i * 3, i + 1, i * 3),
                )

    def test_pairs_are_new_tuples(self):
        d = {"a": 1, "b": 2}
        kept = []
        for i in range(300):
            p, q = d.items()
            kept.append(p)
            self.assertEqual((p, q), (("a", 1), ("b", 2)))
        self.assertEqual(len({id(p) for p in kept}), 300)

    def test_sets(self):
        s = {1, 2, 3}
        fs = frozenset(("x", "y"))

        def body(i):
            a, b, c = s
            d, e = fs
            f, g = {i, -1 - i}
            return sorted((a, b, c)), sorted((d, e)), sorted((f, g))

        hot(self, body, lambda i: ([1, 2, 3], ["x", "y"], [-1 - i, i]))

    def test_dict_subclass_and_ordered_dict(self):
        import collections

        class D(dict):
            def __iter__(self):
                return iter(("p", "q"))

        d = D(a=1, b=2)
        od = collections.OrderedDict(x=1, y=2)
        od.move_to_end("x")

        def body(i):
            a, b = d
            c, e = od
            (k1, v1), (k2, v2) = od.items()
            return a, b, c, e, k1, v1, k2, v2

        hot(self, body, lambda i: ("p", "q", "y", "x", "y", 2, "x", 1))


class Iterators(unittest.TestCase):
    def test_native_adapters(self):
        parts = ["1", "2"]
        xs = (1, 2)
        ys = [3, 4]

        def body(i):
            a, b = map(int, parts)
            c, d = zip(xs, ys)
            e, f = reversed(ys)
            (i0, g), (i1, h) = enumerate(ys)
            j, k = iter(xs)
            m, n = map(lambda v: v + i, xs)
            return a, b, c, d, e, f, i0, g, i1, h, j, k, m, n

        hot(
            self,
            body,
            lambda i: (1, 2, (1, 3), (2, 4), 4, 3, 0, 3, 1, 4, 1, 2, 1 + i, 2 + i),
        )

    def test_generators_and_instances(self):
        class Two:
            def __iter__(self):
                yield "p"
                yield "q"

        two = Two()

        def gen(i):
            yield i
            yield i + 1

        def body(i):
            a, b = gen(i)
            c, d = (v * 2 for v in (i, 1))
            e, f = two
            return a, b, c, d, e, f

        hot(self, body, lambda i: (i, i + 1, i * 2, 2, "p", "q"))

    def test_named_iterator_keeps_the_rest(self):
        for n in SIZES:
            for i in range(n):
                it = iter([i, i + 1, i + 2, i + 3])
                a, b = next(it), next(it)
                c, d = it
                self.assertEqual((a, b, c, d, list(it)), (i, i + 1, i + 2, i + 3, []))
                it = iter([i, i + 1, i + 2])
                next(it)
                with self.assertRaises(ValueError) as cm:
                    c, d, e = it
                self.assertEqual(
                    str(cm.exception), "not enough values to unpack (expected 3, got 2)"
                )
                self.assertEqual(list(it), [])
                it = iter([i, i + 1, i + 2, i + 3, i + 4])
                with self.assertRaises(ValueError) as cm:
                    c, d = it
                self.assertEqual(str(cm.exception), "too many values to unpack (expected 2)")
                # (The failed unpacking took one item too many, no more.)
                self.assertEqual(list(it), [i + 3, i + 4])

    def test_shared_map_keeps_the_rest(self):
        for n in SIZES:
            for i in range(n):
                m = map(abs, [-i, -1, -2, -3, -4, -5])
                a, b = next(m), next(m)
                with self.assertRaises(ValueError):
                    c, d = m
                self.assertEqual((a, b, list(m)), (i, 1, [5]))
                m = map(abs, [-i, -1])
                c, d = m
                self.assertEqual((c, d, list(m)), (i, 1, []))

    def test_too_few_and_too_many(self):
        def unpack2(x):
            a, b = x
            return a, b

        cases = (
            (lambda: map(int, ["1"]), "not enough values to unpack (expected 2, got 1)"),
            (lambda: map(int, "123"), "too many values to unpack (expected 2)"),
            (lambda: zip((1,), (2,)), "not enough values to unpack (expected 2, got 1)"),
            (lambda: reversed([1, 2, 3]), "too many values to unpack (expected 2)"),
            (lambda: iter(()), "not enough values to unpack (expected 2, got 0)"),
            (lambda: "abc", "too many values to unpack (expected 2)"),
            (lambda: "a", "not enough values to unpack (expected 2, got 1)"),
            (lambda: b"abc", "too many values to unpack (expected 2)"),
            (lambda: range(3), "too many values to unpack (expected 2)"),
            (lambda: range(1), "not enough values to unpack (expected 2, got 1)"),
            (lambda: {1, 2, 3}, "too many values to unpack (expected 2)"),
            (lambda: {"a": 1}, "not enough values to unpack (expected 2, got 1)"),
            (lambda: {"a": 1, "b": 2, "c": 3}.values(), "too many values to unpack (expected 2)"),
        )
        for n in SIZES:
            for i in range(n):
                make, message = cases[i % len(cases)]
                self.assertEqual(unpack2(map(int, ["4", "5"])), (4, 5))
                with self.assertRaises(ValueError) as cm:
                    unpack2(make())
                self.assertEqual(str(cm.exception), message)
        with self.assertRaises(ValueError) as cm:
            unpack2({"a": 1, "b": 2, "c": 3})
        self.assertEqual(str(cm.exception), "too many values to unpack (expected 2, got 3)")

    def test_callback_raises_partway(self):
        calls = []

        def unpack3(x):
            a, b, c = x
            return a, b, c

        for n in SIZES:
            for i in range(n):
                self.assertEqual(unpack3(map(int, ["1", "2", "3"])), (1, 2, 3))
                if i % 7 == 3:
                    del calls[:]

                    def conv(s):
                        calls.append(s)
                        return int(s)

                    with self.assertRaises(ValueError) as cm:
                        unpack3(map(int, ["1", "x", "3"]))
                    self.assertIn("'x'", str(cm.exception))
                    with self.assertRaises(ValueError):
                        unpack3(map(conv, ["1", "x", "3"]))
                    self.assertEqual(calls, ["1", "x"])

    def test_iterator_that_ends_after_other_unpackings(self):
        # One that a failed unpacking left partway doesn't feed the next
        # unpacking of another iterator.
        def unpack2(x):
            a, b = x
            return a, b

        for n in SIZES:
            for i in range(n):
                with self.assertRaises(ValueError):
                    unpack2(map(int, ["7", "8", "9"]))
                self.assertEqual(unpack2(map(int, ["1", "2"])), (1, 2))
                self.assertEqual(unpack2(iter((i, i))), (i, i))


class Lifetimes(unittest.TestCase):
    def test_temporary_source_dies_with_the_unpacking(self):
        for n in SIZES:
            for i in range(n):
                del LOG[:]
                a, b = map(type, [Noted("x"), Noted("y")])
                self.assertEqual((a, b, LOG), (Noted, Noted, ["y", "x"]))
                del LOG[:]
                (c,) = {Noted("k"): 1}.values()
                self.assertEqual((c, LOG), (1, ["k"]))
                del LOG[:]
                x, y = {"a": Noted("v"), "b": 2}
                self.assertEqual((x, y, LOG), ("a", "b", ["v"]))

    def test_items_outlive_their_source(self):
        for n in SIZES:
            for i in range(n):
                del LOG[:]
                a, b = {"p": Noted("p"), "q": Noted("q")}.values()
                self.assertEqual(LOG, [])
                self.assertEqual((a.name, b.name), ("p", "q"))
                del a
                self.assertEqual(LOG, ["p"])
                del b
                self.assertEqual(LOG, ["p", "q"])


class Literals(unittest.TestCase):
    def test_each_literal_is_its_own_object(self):
        for n in SIZES:
            kept = []
            for i in range(n):
                t = []
                d = {}
                s = {i}
                u = [i]
                kept.append((t, d, s, u))
                t = [i, i]
                d = {"k": i}
            self.assertEqual(len({id(x) for row in kept for x in row}), 4 * n)
            self.assertTrue(all(row[0] == [] and row[1] == {} for row in kept))
            self.assertEqual([row[3][0] for row in kept], list(range(n)))

    def test_dropped_literals_and_what_they_held(self):
        for n in SIZES:
            for i in range(n):
                del LOG[:]
                t = [Noted("a")]
                t = [Noted("b")]
                self.assertEqual(LOG, ["a"])
                t = {}
                self.assertEqual(LOG, ["a", "b"])
                t = {"k": Noted("c")}
                t = []
                self.assertEqual(LOG, ["a", "b", "c"])
                t.append(i)
                u = []
                self.assertEqual((t, u), ([i], []))
                self.assertIsNot(t, u)

    def test_weakly_referenced_set_literal(self):
        import weakref

        for n in SIZES:
            for i in range(n):
                s = {i}
                r = weakref.ref(s)
                s = {i + 1}
                self.assertIsNone(r())
                s2 = {i + 2}
                self.assertIsNone(r())
                self.assertEqual((s, s2), ({i + 1}, {i + 2}))

    def test_literals_survive_a_collection(self):
        import gc

        for n in (2, 300):
            for i in range(n):
                t = []
                t = []
                if i % 50 == 0:
                    gc.collect()
                u = []
                u.append(u)
                t.append(i)
                self.assertEqual(t, [i])
                self.assertIs(u[0], u)
                self.assertTrue(gc.is_tracked(t))


if __name__ == "__main__":
    unittest.main()
