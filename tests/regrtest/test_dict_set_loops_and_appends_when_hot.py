"""Loops over dicts, their views and sets, and lists built by appending,
once the code is hot: the same items in the same order, the same errors
for a container that changes under its loop, and iterators that stay
exhausted, whatever the dict has been through (removals, growth, a
subclass)."""
import collections
import unittest

SIZES = (2, 300, 20000)


def keys_of(n, d):
    out = None
    for i in range(n):
        out = []
        for k in d:
            out.append(k)
    return out


def values_of(n, d):
    out = None
    for i in range(n):
        out = []
        for v in d.values():
            out.append(v)
    return out


def items_of(n, d):
    out = None
    for i in range(n):
        out = []
        for k, v in d.items():
            out.append((k, v))
    return out


def whole_items_of(n, d):
    out = None
    for i in range(n):
        out = []
        for kv in d.items():
            out.append(kv)
    return out


def comp_of(n, d):
    out = None
    for i in range(n):
        out = ([k for k in d], [v for v in d.values()], [(k, v) for k, v in d.items()])
    return out


def members_of(n, s):
    out = None
    for i in range(n):
        out = []
        for x in s:
            out.append(x)
    return out


def sum_keys(n, d):
    t = 0
    for i in range(n):
        for k in d:
            t += k
        for v in d.values():
            t += v
    return t


def grow_in_loop(n, d, at):
    seen = 0
    for i in range(n):
        for k in d:
            seen += 1
            if i == at:
                d[("new", seen)] = 1
    return seen


def grow_in_values_loop(n, d, at):
    seen = 0
    for i in range(n):
        for v in d.values():
            seen += 1
            if i == at:
                d[("new", seen)] = 1
    return seen


def grow_in_items_loop(n, d, at):
    seen = 0
    for i in range(n):
        for k, v in d.items():
            seen += 1
            if i == at:
                d[("new", seen)] = 1
    return seen


def grow_set_in_loop(n, s, at):
    seen = 0
    for i in range(n):
        for x in s:
            seen += 1
            if i == at:
                s.add(("new", seen))
    return seen


def replace_in_loop(n, d):
    for i in range(n):
        for k in d:
            d[k] = i
        for k, v in d.items():
            d[k] = v + 1
    return d


def swap_key_in_loop(n, d, at):
    # A removal and an insertion leave the size as it was.
    seen = 0
    for i in range(n):
        for k in d:
            seen += 1
            if i == at:
                del d[k]
                d[("other", seen)] = 0
    return seen


def shared_iterator(n, d):
    left = None
    for i in range(n):
        it = iter(d)
        for k in it:
            pass
        left = (next(it, "done"), next(it, "done"))
        it = iter(d.items())
        for k, v in it:
            pass
        left += (next(it, "done"),)
        it = iter(d.values())
        for v in it:
            break
        left += (list(it),)
    return left


def comp_copy(n, src):
    out = None
    for i in range(n):
        out = [x for x in src]
    return out


def comp_exprs(n, src):
    out = None
    for i in range(n):
        out = ([x for x in src if x], [(x, x) for x in src], [[x] for x in src])
    return out


def append_kinds(n, items):
    out = None
    for i in range(n):
        out = []
        for x in items:
            out.append(x)
            out.append(i)
            out.append(None)
    return out


def append_self(n):
    l = []
    for i in range(n):
        l.append(l)
        l.append(i)
    return l


def append_while_looping(n):
    out = None
    for i in range(n):
        out = [0]
        for x in out:
            if len(out) < 40:
                out.append(x + 1)
    return out


def append_to_alias(n):
    a = []
    b = a
    for i in range(n):
        a.append(i)
        b.append(-i)
    return a, b


class Tracked:
    alive = 0

    def __init__(self):
        Tracked.alive += 1

    def __del__(self):
        Tracked.alive -= 1


def append_fresh(n):
    counts = []
    for i in range(n):
        l = []
        l.append(Tracked())
        l.append(Tracked())
        counts.append(Tracked.alive)
        l = None
        counts.append(Tracked.alive)
    return counts


def holed(size):
    d = {i: str(i) for i in range(size)}
    for i in range(0, size, 3):
        del d[i]
    return d


class DictLoops(unittest.TestCase):
    def dicts(self):
        yield {}
        yield {1: "a"}
        yield {i: i * 2 for i in range(70)}
        yield {str(i): i for i in range(70)}
        yield {(i, str(i)): [i] for i in range(9)}
        yield {None: 1, True: 2, 2.5: 3, "s": 4, b"b": 5, (): 6}
        yield holed(40)
        d = holed(64)
        d[1000] = "late"
        d[0] = "again"
        yield d
        d = {i: i for i in range(30)}
        d.pop(29)
        d.pop(0)
        d.popitem()
        yield d

    def test_keys_values_items(self):
        for d in self.dicts():
            for n in SIZES:
                self.assertEqual(keys_of(n, d), list(d.keys()))
                self.assertEqual(values_of(n, d), list(d.values()))
                self.assertEqual(items_of(n, d), list(d.items()))
                self.assertEqual(whole_items_of(n, d), list(d.items()))
                self.assertEqual(
                    comp_of(n, d), (list(d), list(d.values()), list(d.items()))
                )

    def test_values_keep_identity(self):
        d = {i: object() for i in range(20)}
        want = list(d.values())
        for n in SIZES:
            got = values_of(n, d)
            self.assertTrue(all(a is b for a, b in zip(got, want)))
            got = items_of(n, d)
            self.assertTrue(all(a[1] is b for a, b in zip(got, want)))

    def test_int_keys_and_values(self):
        d = {i: i + 1 for i in range(50)}
        d[1 << 70] = -(1 << 70)
        d[True] = 2
        for n in SIZES:
            self.assertEqual(sum_keys(n, d), n * (sum(d) + sum(d.values())))

    def test_subclasses_and_other_mappings(self):
        class D(dict):
            pass

        class Keyed(dict):
            def __iter__(self):
                return iter(sorted(dict.keys(self), reverse=True))

        od = collections.OrderedDict((i, -i) for i in range(12))
        od.move_to_end(3)
        dd = collections.defaultdict(list, {i: [i] for i in range(12)})
        k = Keyed({i: i for i in range(12)})
        for n in SIZES:
            self.assertEqual(keys_of(n, D(a=1, b=2)), ["a", "b"])
            self.assertEqual(items_of(n, D(a=1, b=2)), [("a", 1), ("b", 2)])
            self.assertEqual(keys_of(n, od), list(od.keys()))
            self.assertEqual(keys_of(n, od)[-1], 3)
            self.assertEqual(values_of(n, od), list(od.values()))
            self.assertEqual(items_of(n, od), list(od.items()))
            self.assertEqual(items_of(n, dd), list(dd.items()))
            self.assertEqual(keys_of(n, k), list(range(11, -1, -1)))
            self.assertEqual(len(dd), 12)

    def test_one_site_many_kinds(self):
        kinds = [
            {1: 2, 3: 4},
            [1, 3],
            (1, 3),
            {1, 3},
            frozenset({1, 3}),
            {1: 2, 3: 4}.keys(),
            range(1, 5, 2),
            collections.deque([1, 3]),
        ]
        for n in SIZES:
            for kind in kinds:
                self.assertEqual(sorted(keys_of(n, kind)), [1, 3])
            self.assertEqual(keys_of(n, "13"), ["1", "3"])
            self.assertEqual(keys_of(n, b"13"), [49, 51])

    def test_size_change_raises(self):
        for n in SIZES:
            for grow in (grow_in_loop, grow_in_values_loop, grow_in_items_loop):
                for at in (0, n - 1):
                    d = {i: i for i in range(6)}
                    with self.assertRaises(RuntimeError) as cm:
                        grow(n, d, at)
                    self.assertIn("changed size during iteration", str(cm.exception))
                    self.assertEqual(len(d), 7)
                self.assertEqual(grow(n, {i: i for i in range(6)}, -1), 6 * n)
            for at in (0, n - 1):
                s = set(range(6))
                with self.assertRaises(RuntimeError) as cm:
                    grow_set_in_loop(n, s, at)
                self.assertIn("changed size during iteration", str(cm.exception))
                self.assertEqual(len(s), 7)

    def test_same_size_key_change_raises(self):
        for n in SIZES:
            for at in (0, n - 1):
                d = {i: i for i in range(6)}
                with self.assertRaises(RuntimeError) as cm:
                    swap_key_in_loop(n, d, at)
                self.assertIn("keys changed during iteration", str(cm.exception))

    def test_value_replacement_is_allowed(self):
        for n in SIZES:
            d = replace_in_loop(n, {i: None for i in range(9)})
            self.assertEqual(d, dict.fromkeys(range(9), n))

    def test_iterators_stay_exhausted(self):
        d = {i: i * i for i in range(5)}
        for n in SIZES:
            self.assertEqual(
                shared_iterator(n, d), ("done", "done", "done", [1, 4, 9, 16])
            )


class SetLoops(unittest.TestCase):
    def test_members(self):
        sets = [
            set(),
            {1},
            set(range(70)),
            {str(i) for i in range(70)},
            frozenset(range(0, 40, 3)),
            {None, True, 2.5, "s", b"b", ()},
        ]
        s = set(range(64))
        for i in range(0, 64, 3):
            s.discard(i)
        s.add(1000)
        sets.append(s)
        for s in sets:
            for n in SIZES:
                got = members_of(n, s)
                self.assertEqual(got, list(s))
                self.assertEqual(len(got), len(s))
                self.assertEqual(set(got), s)


class Appends(unittest.TestCase):
    def test_comprehension_copies(self):
        srcs = [
            [],
            [1],
            list(range(100)),
            [str(i) for i in range(33)],
            [None, True, 2.5, "s", b"b", (), [], {}],
            tuple(range(17)),
            range(65),
            "abc",
        ]
        for src in srcs:
            for n in SIZES:
                self.assertEqual(comp_copy(n, src), list(src))
                self.assertEqual(
                    comp_exprs(n, src),
                    (
                        list(filter(None, src)),
                        list(zip(src, src)),
                        [[x] for x in list(src)],
                    ),
                )

    def test_comprehension_items_keep_identity(self):
        src = [object() for i in range(40)]
        for n in SIZES:
            got = comp_copy(n, src)
            self.assertIsNot(got, src)
            self.assertTrue(all(a is b for a, b in zip(got, src)))

    def test_append_method(self):
        items = [1, "s", 2.5, None, (1, 2), [3], 1 << 80]
        for n in SIZES:
            want = []
            for x in items:
                want += [x, n - 1, None]
            self.assertEqual(append_kinds(n, items), want)

    def test_append_self_and_alias(self):
        for n in SIZES:
            l = append_self(n)
            self.assertEqual(len(l), 2 * n)
            self.assertIs(l[0], l)
            self.assertIs(l[-2], l)
            self.assertEqual(l[1::2], list(range(n)))
            a, b = append_to_alias(n)
            self.assertIs(a, b)
            self.assertEqual(len(a), 2 * n)
            self.assertEqual(a[-2:], [n - 1, -(n - 1)])

    def test_append_while_looping(self):
        for n in SIZES:
            self.assertEqual(append_while_looping(n), list(range(40)))

    def test_appended_items_released_with_the_list(self):
        for n in SIZES:
            Tracked.alive = 0
            self.assertEqual(append_fresh(n), [2, 0] * n)


if __name__ == "__main__":
    unittest.main()
