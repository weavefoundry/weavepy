"""Bulk drains of dict, dict view and set iterators under zip, enumerate,
reversed and the collecting builtins: same items, same iterator state and
same errors as stepping them one at a time."""

import collections
import itertools
import unittest


def make():
    return {"k%d" % i: i for i in range(6)}


class ZipOverTables(unittest.TestCase):
    def test_two_dicts(self):
        d, e = make(), {i: str(i) for i in range(4)}
        for _ in range(300):
            got = list(zip(d, e))
        self.assertEqual(got, [("k0", 0), ("k1", 1), ("k2", 2), ("k3", 3)])
        self.assertEqual(dict(zip(d.values(), d)), {i: "k%d" % i for i in range(6)})
        self.assertEqual(list(zip(d.items(), d.values()))[-1], (("k5", 5), 5))

    def test_mixed_sources(self):
        d = make()
        s = {1, 2, 3}
        for _ in range(300):
            a = list(zip(d, [10, 20, 30]))
            b = list(zip((7, 8), d.values(), s))
            c = [*zip(s, d)]
        self.assertEqual(a, [("k0", 10), ("k1", 20), ("k2", 30)])
        self.assertEqual([r[:2] for r in b], [(7, 0), (8, 1)])
        self.assertEqual(sorted(x for x, _ in c), [1, 2, 3])
        self.assertEqual([k for _, k in c], ["k0", "k1", "k2"])

    def test_first_source_gives_one_more(self):
        # zip takes an item from each source before the exhausted one.
        for _ in range(300):
            d = make()
            it = iter(d)
            rows = list(zip(it, "ab"))
            rest = list(it)
        self.assertEqual(rows, [("k0", "a"), ("k1", "b")])
        self.assertEqual(rest, ["k3", "k4", "k5"])
        for _ in range(300):
            it = iter(d)
            rows = list(zip("ab", it))
            rest = list(it)
        self.assertEqual(rest, ["k2", "k3", "k4", "k5"])

    def test_iterator_ends_for_good(self):
        for _ in range(300):
            d = make()
            it = iter(d)
            vals = iter(d.values())
            rows = list(zip(it, vals))
            d["late"] = 1
            after = list(it)
            # The second source never took its end step: it still checks.
            with self.assertRaises(RuntimeError):
                list(vals)
        self.assertEqual(len(rows), 6)
        self.assertEqual(after, [])

    def test_partly_stepped(self):
        for _ in range(300):
            d = make()
            it = iter(d.items())
            first = next(it)
            rows = list(zip(it, range(100)))
        self.assertEqual(first, ("k0", 0))
        self.assertEqual(rows[0], (("k1", 1), 0))
        self.assertEqual(len(rows), 5)

    def test_same_iterator_twice(self):
        d = make()
        for _ in range(300):
            it = iter(d)
            rows = list(zip(it, it))
        self.assertEqual(rows, [("k0", "k1"), ("k2", "k3"), ("k4", "k5")])

    def test_changed_size_raises(self):
        for _ in range(300):
            d = make()
            it = iter(d)
            d["new"] = 1
            with self.assertRaises(RuntimeError):
                list(zip(it, range(10)))
        for _ in range(300):
            d = make()
            it = iter(d)
            next(it)
            del d["k4"]
            with self.assertRaises(RuntimeError):
                list(zip(range(10), it))
        for _ in range(300):
            s = {1, 2, 3}
            it = iter(s)
            s.add(4)
            with self.assertRaises(RuntimeError):
                list(zip(it, range(10)))

    def test_keys_changed_raises(self):
        for _ in range(300):
            d = make()
            it = iter(d)
            next(it)
            del d["k0"]
            d["other"] = 5
            with self.assertRaises(RuntimeError):
                list(zip(it, range(10)))

    def test_changed_before_first_step(self):
        # Same size, different keys, before any step: no error.
        for _ in range(300):
            d = make()
            it = iter(d)
            del d["k0"]
            d["z"] = 9
            rows = list(zip(it, range(10)))
        self.assertEqual([k for k, _ in rows], ["k1", "k2", "k3", "k4", "k5", "z"])

    def test_ordered_dict_and_subclass(self):
        od = collections.OrderedDict(make())

        class D(dict):
            pass

        sub = D(make())
        for _ in range(300):
            a = list(zip(od, od.values()))
            b = list(zip(sub, sub.items()))
            c = list(enumerate(od))
            e = list(reversed(od))
        self.assertEqual(a[2], ("k2", 2))
        self.assertEqual(b[5], ("k5", ("k5", 5)))
        self.assertEqual(c[1], (1, "k1"))
        self.assertEqual(e[0], "k5")

    def test_strict(self):
        d = make()
        for _ in range(300):
            ok = list(zip(d, d.values(), strict=True))
            with self.assertRaises(ValueError):
                list(zip(d, "ab", strict=True))
        self.assertEqual(len(ok), 6)


class EnumerateOverTables(unittest.TestCase):
    def test_enumerate(self):
        d = make()
        fs = frozenset(["a"])
        for _ in range(300):
            a = list(enumerate(d))
            b = list(enumerate(d.items(), 5))
            c = dict(enumerate(d.values()))
            e = list(enumerate(fs))
            f = tuple(enumerate(d))
        self.assertEqual(a, [(i, "k%d" % i) for i in range(6)])
        self.assertEqual(b[0], (5, ("k0", 0)))
        self.assertEqual(b[-1], (10, ("k5", 5)))
        self.assertEqual(c, {i: i for i in range(6)})
        self.assertEqual(e, [(0, "a")])
        self.assertEqual(f, tuple(a))

    def test_enumerate_state(self):
        for _ in range(300):
            d = make()
            it = iter(d)
            en = enumerate(it)
            first = next(en)
            rest = list(en)
            d["late"] = 1
            after = (list(en), list(it))
        self.assertEqual(first, (0, "k0"))
        self.assertEqual(rest[0], (1, "k1"))
        self.assertEqual(len(rest), 5)
        self.assertEqual(after, ([], []))

    def test_enumerate_changed(self):
        for _ in range(300):
            d = make()
            en = enumerate(d)
            next(en)
            d["new"] = 1
            with self.assertRaises(RuntimeError):
                list(en)

    def test_big_count(self):
        d = make()
        big = 1 << 70
        for _ in range(300):
            got = list(enumerate(d, big))
        self.assertEqual(got[1], (big + 1, "k1"))


class ReversedAndCollected(unittest.TestCase):
    def test_reversed(self):
        d = make()
        for _ in range(300):
            a = list(reversed(d))
            b = list(reversed(d.items()))
            c = tuple(reversed(d.values()))
            e = sorted(reversed(d))
            f = [k for k in reversed(d)]
        self.assertEqual(a, ["k5", "k4", "k3", "k2", "k1", "k0"])
        self.assertEqual(b[0], ("k5", 5))
        self.assertEqual(c, (5, 4, 3, 2, 1, 0))
        self.assertEqual(e, sorted(d))
        self.assertEqual(f, a)

    def test_reversed_partly_stepped(self):
        for _ in range(300):
            d = make()
            it = reversed(d)
            first = next(it)
            rest = list(it)
            again = list(it)
        self.assertEqual(first, "k5")
        self.assertEqual(rest, ["k4", "k3", "k2", "k1", "k0"])
        self.assertEqual(again, [])

    def test_reversed_changed(self):
        for _ in range(300):
            d = make()
            it = reversed(d)
            next(it)
            d["new"] = 1
            with self.assertRaises(RuntimeError):
                list(it)

    def test_iter_collected(self):
        d = make()
        s = {3, 1, 2}
        for _ in range(300):
            it = iter(d)
            next(it)
            a = list(it)
            b = sorted(iter(s))
            c = tuple(iter(d.items()))
            e = max(iter(d.values()))
            f = set(iter(d))
            g = "".join(iter(d))
        self.assertEqual(a, ["k1", "k2", "k3", "k4", "k5"])
        self.assertEqual(b, [1, 2, 3])
        self.assertEqual(c[0], ("k0", 0))
        self.assertEqual(e, 5)
        self.assertEqual(f, set(d))
        self.assertEqual(g, "k0k1k2k3k4k5")

    def test_removed_entries(self):
        # A dict with removed entries in the middle.
        for _ in range(300):
            d = make()
            del d["k1"], d["k3"]
            a = list(zip(d, d.values()))
            b = list(enumerate(d))
            c = list(reversed(d))
            it = iter(d)
            next(it)
            e = list(zip(it, range(9)))
        self.assertEqual(a, [("k0", 0), ("k2", 2), ("k4", 4), ("k5", 5)])
        self.assertEqual(b, [(0, "k0"), (1, "k2"), (2, "k4"), (3, "k5")])
        self.assertEqual(c, ["k5", "k4", "k2", "k0"])
        self.assertEqual(e, [("k2", 0), ("k4", 1), ("k5", 2)])

    def test_last_reference(self):
        # The iterator holds the only reference to the dict.
        log = []

        class Loud:
            def __init__(self, n):
                self.n = n

            def __del__(self):
                log.append(self.n)

        for _ in range(50):
            del log[:]
            rows = list(zip(iter({1: Loud(1), 2: Loud(2)}.values()), "ab"))
            self.assertEqual([r[0].n for r in rows], [1, 2])
            self.assertEqual(log, [])
            del rows
            self.assertEqual(sorted(log), [1, 2])
            del log[:]
            got = list(enumerate(iter({1: Loud(3)}.values())))
            self.assertEqual(got[0][1].n, 3)
            del got
            self.assertEqual(log, [3])

    def test_adapters(self):
        d = make()
        for _ in range(300):
            a = list(itertools.islice(zip(d, d.values()), 2))
            b = list(map(lambda p: p[0], zip(d.values(), d)))
            c = [i for i, _ in enumerate(d.items())]
        self.assertEqual(a, [("k0", 0), ("k1", 1)])
        self.assertEqual(b, [0, 1, 2, 3, 4, 5])
        self.assertEqual(c, [0, 1, 2, 3, 4, 5])


class ChainSliceAccumulate(unittest.TestCase):
    def test_chain(self):
        d = make()
        e = {1: "a", 2: "b"}
        s = frozenset([9])
        for _ in range(300):
            a = list(itertools.chain(d, e))
            b = list(itertools.chain(d.values(), [7], s, e.items()))
            c = list(itertools.chain.from_iterable([e, d.items(), "xy"]))
            f = tuple(itertools.chain(e, e))
        self.assertEqual(a, ["k0", "k1", "k2", "k3", "k4", "k5", 1, 2])
        self.assertEqual(b, [0, 1, 2, 3, 4, 5, 7, 9, (1, "a"), (2, "b")])
        self.assertEqual(c[:3], [1, 2, ("k0", 0)])
        self.assertEqual(c[-2:], ["x", "y"])
        self.assertEqual(f, (1, 2, 1, 2))

    def test_chain_sees_later_changes(self):
        for _ in range(300):
            d = make()
            c = itertools.chain([0], d)
            first = next(c)
            d["late"] = 1
            rest = list(c)
        self.assertEqual(first, 0)
        self.assertEqual(rest[-1], "late")
        self.assertEqual(len(rest), 7)

    def test_chain_partly_stepped(self):
        for _ in range(300):
            d = make()
            c = itertools.chain(d, d.values())
            head = [next(c), next(c)]
            rest = list(c)
            d["new"] = 1
            again = list(c)
        self.assertEqual(head, ["k0", "k1"])
        self.assertEqual(rest, ["k2", "k3", "k4", "k5", 0, 1, 2, 3, 4, 5])
        self.assertEqual(again, [])

    def test_islice(self):
        d = make()
        s = {5}
        for _ in range(300):
            a = list(itertools.islice(d, 2))
            b = list(itertools.islice(d.items(), 1, None, 2))
            c = list(itertools.islice(d, 5, 3))
            e = list(itertools.islice(d.values(), 4, 100))
            f = list(itertools.islice(s, 3))
            g = list(itertools.islice(reversed(d), 2))
        self.assertEqual(a, ["k0", "k1"])
        self.assertEqual(b, [("k1", 1), ("k3", 3), ("k5", 5)])
        self.assertEqual(c, [])
        self.assertEqual(e, [4, 5])
        self.assertEqual(f, [5])
        self.assertEqual(g, ["k5", "k4"])

    def test_islice_shared_cursor(self):
        for _ in range(300):
            d = make()
            it = iter(d)
            a = list(itertools.islice(it, 2))
            b = list(it)
        self.assertEqual(a, ["k0", "k1"])
        self.assertEqual(b, ["k2", "k3", "k4", "k5"])
        for _ in range(300):
            d = make()
            sl = itertools.islice(d, 4)
            d["new"] = 1
            with self.assertRaises(RuntimeError):
                list(sl)

    def test_islice_of_big_dict(self):
        big = dict.fromkeys(range(5000))
        for _ in range(300):
            got = list(itertools.islice(big, 3))
        self.assertEqual(got, [0, 1, 2])
        for _ in range(300):
            got = list(zip(big, "ab"))
        self.assertEqual(got, [(0, "a"), (1, "b")])

    def test_accumulate(self):
        d = make()
        f = {"a": 1.5, "b": 2.0}
        for _ in range(300):
            a = list(itertools.accumulate(d.values()))
            b = list(itertools.accumulate(d.values(), initial=10))
            c = list(itertools.accumulate(f.values()))
            e = list(itertools.accumulate(d))
            g = list(itertools.accumulate({3, 3}))
        self.assertEqual(a, [0, 1, 3, 6, 10, 15])
        self.assertEqual(b, [10, 10, 11, 13, 16, 20, 25])
        self.assertEqual(c, [1.5, 3.5])
        self.assertEqual(e[-1], "k0k1k2k3k4k5")
        self.assertEqual(g, [3])

    def test_accumulate_ends_for_good(self):
        for _ in range(300):
            d = make()
            it = iter(d.values())
            acc = itertools.accumulate(it)
            got = list(acc)
            d["late"] = 1
            after = (next(acc, "end"), list(it))
        self.assertEqual(got[-1], 15)
        self.assertEqual(after, ("end", []))

    def test_accumulate_changed(self):
        for _ in range(300):
            d = make()
            acc = itertools.accumulate(d.values())
            next(acc)
            d["new"] = 1
            with self.assertRaises(RuntimeError):
                list(acc)


def model_zip(rows):
    """What zip yields over iterators of `rows`, and what each has left."""
    pos = [0] * len(rows)
    out = []
    while True:
        row = []
        for k, r in enumerate(rows):
            if pos[k] >= len(r):
                return out, [list(r[p:]) for r, p in zip(rows, pos)]
            row.append(r[pos[k]])
            pos[k] += 1
        out.append(tuple(row))


class WideZips(unittest.TestCase):
    def test_transpose(self):
        m = [[i * 10 + j for j in range(6)] for i in range(12)]
        want = [tuple(m[i][j] for i in range(12)) for j in range(6)]
        for _ in range(300):
            a = list(zip(*m))
            b = [col for col in zip(*m)]
            c = [sum(col) for col in zip(*m)]
            d = list(map(list, zip(*m)))
        self.assertEqual(a, want)
        self.assertEqual(b, want)
        self.assertEqual(c, [sum(col) for col in want])
        self.assertEqual(d, [list(col) for col in want])
        t = [tuple(r) for r in m] * 4
        for _ in range(300):
            e = list(zip(*t))
        self.assertEqual(len(e), 6)
        self.assertEqual(len(e[0]), 48)
        self.assertEqual(e[5][47], m[11][5])

    def test_columns_are_separate_tuples(self):
        m = [[i, i + 1, i + 2] for i in range(10)]
        for _ in range(300):
            cols = []
            for col in zip(*m):
                cols.append(col)
        self.assertEqual(cols[0], tuple(range(10)))
        self.assertEqual(cols[2], tuple(range(2, 12)))
        self.assertIsNot(cols[0], cols[1])
        self.assertIsNot(cols[1], cols[2])

    def test_uneven_rows(self):
        shapes = [
            [5, 5, 5, 5, 5, 5, 5, 5, 5, 3, 5, 5],
            [2, 5, 5, 5, 5, 5, 5, 5, 5, 5],
            [5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 0],
            [4, 4, 4, 4, 4, 4, 4, 4, 4, 9],
        ]
        for shape in shapes:
            rows = [list(range(k * 100, k * 100 + n)) for k, n in enumerate(shape)]
            want, want_left = model_zip(rows)
            for _ in range(100):
                its = [iter(r) for r in rows]
                got = list(zip(*its))
                left = [list(it) for it in its]
            self.assertEqual(got, want)
            self.assertEqual(left, want_left)
            for _ in range(100):
                its = [iter(r) for r in rows]
                got = [row for row in zip(*its)]
                left = [list(it) for it in its]
            self.assertEqual(got, want)
            self.assertEqual(left, want_left)

    def test_one_iterator_many_times(self):
        for _ in range(300):
            it = iter(range(35))
            got = list(zip(*[it] * 10))
            rest = list(it)
        self.assertEqual(len(got), 3)
        self.assertEqual(got[2], tuple(range(20, 30)))
        self.assertEqual(rest, [])
        for _ in range(300):
            it = iter(list(range(35)))
            got = [row for row in zip(*[it] * 10)]
        self.assertEqual(got[1], tuple(range(10, 20)))

    def test_mixed_wide_sources(self):
        d = make()
        rows = [list(range(6)) for _ in range(9)]

        def gen():
            yield from range(6)

        for _ in range(300):
            a = list(zip(*rows, d, d.values()))
            b = list(zip(*rows, gen()))
            c = list(zip(d, *rows, reversed(d)))
        self.assertEqual(a[5], (5,) * 9 + ("k5", 5))
        self.assertEqual(b[0], (0,) * 10)
        self.assertEqual(c[0], ("k0",) + (0,) * 9 + ("k5",))
        self.assertEqual(len(c), 6)

    def test_wide_strict(self):
        rows = [list(range(4)) for _ in range(10)]
        short = rows[:9] + [[1]]
        for _ in range(300):
            ok = list(zip(*rows, strict=True))
            with self.assertRaises(ValueError):
                list(zip(*short, strict=True))
        self.assertEqual(len(ok), 4)

    def test_rows_changing_under_the_loop(self):
        for _ in range(100):
            rows = [list(range(5)) for _ in range(10)]
            got = []
            for col in zip(*rows):
                got.append(col)
                if len(got) == 2:
                    rows[3].append(99)
                    del rows[7][3:]
        self.assertEqual(len(got), 3)
        self.assertEqual(got[2], (2,) * 10)

    def test_removed_dict_entries_in_wide_zip(self):
        for _ in range(100):
            d = make()
            del d["k2"]
            rows = [list(range(5)) for _ in range(9)]
            got = list(zip(*rows, d))
        self.assertEqual([r[-1] for r in got], ["k0", "k1", "k3", "k4", "k5"])


class RangeBuilds(unittest.TestCase):
    def test_lists_and_tuples(self):
        big = 1 << 62
        top = (1 << 63) - 1
        cases = [
            (7,),
            (0,),
            (5, 5),
            (2, 20, 3),
            (10, 0, -3),
            (-4, 4),
            (0, -9, -2),
            (3, 1),
            (big, big + 3),
            (top - 2, top + 3),
            (-top - 1, -top + 2),
            (top, top - 4, -1),
            (0, 10, big),
            (-5, top, big),
            (top, -top - 1, -top),
            (1 << 70, (1 << 70) + 2),
        ]
        for args in cases:
            r = range(*args)
            want = [r[i] for i in range(len(r))]
            for _ in range(60):
                a = list(range(*args))
                b = tuple(range(*args))
                c = list(r)
                d = [*r]
            self.assertEqual(a, want, args)
            self.assertEqual(b, tuple(want), args)
            self.assertEqual(c, want, args)
            self.assertEqual(d, want, args)
            self.assertTrue(all(type(x) is int for x in a))

    def test_sets(self):
        for _ in range(300):
            a = set(range(8))
            b = frozenset(range(2, 11, 3))
            c = set(range(100))
            d = set(range(3, 0, -1))
            e = set(range(0))
        self.assertEqual(a, {0, 1, 2, 3, 4, 5, 6, 7})
        self.assertEqual(b, frozenset({2, 5, 8}))
        self.assertEqual(len(c), 100)
        self.assertEqual(d, {1, 2, 3})
        self.assertEqual(e, set())
        self.assertIs(type(b), frozenset)

    def test_fresh_lists(self):
        for _ in range(300):
            a = list(range(4))
            b = list(range(4))
            a.append(9)
        self.assertEqual(b, [0, 1, 2, 3])
        self.assertEqual(a, [0, 1, 2, 3, 9])

    def test_kernel_that_builds_and_tests(self):
        # A callee with loops that seldom run, called from a loop, from a
        # comprehension and from native drivers.
        def flips(n):
            perm = list(range(n))
            count = 0
            while perm[0] != 0:
                k = perm[0]
                perm[: k + 1] = perm[k::-1]
                count += 1
            return count

        sevens = [7] * 12
        total = 0
        for _ in range(400):
            for v in sevens:
                total += flips(v)
            total += sum(map(flips, sevens))
            total += max(sevens, key=flips)
            total += len([flips(v) for v in sevens])
        self.assertEqual(total, 400 * (7 + 12))


if __name__ == "__main__":
    unittest.main()
