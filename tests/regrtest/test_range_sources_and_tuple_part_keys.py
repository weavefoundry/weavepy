"""accumulate() and dict(zip()) over range sources, str() of plain
decimals, sort keys and map callbacks that are lambdas returning a
tuple of their argument's parts (lambda p: (p.y, p.x)), and for loops
over chain() and zip() of short lists whose items have finalizers, in
loops warm enough to compile."""

import decimal
import itertools
import unittest
from decimal import Decimal

N = 300


class AccumulateRangeTests(unittest.TestCase):
    def test_ranges(self):
        cases = [range(6), range(0), range(5, 0, -1), range(-3, 10, 4),
                 range(10, 3, -3), range(1, 2)]
        for _ in range(N):
            for r in cases:
                self.assertEqual(list(itertools.accumulate(r)),
                                 [sum(r[:i + 1]) for i in range(len(r))])

    def test_initial(self):
        for _ in range(N):
            self.assertEqual(list(itertools.accumulate(range(4), initial=10)),
                             [10, 10, 11, 13, 16])
            self.assertEqual(list(itertools.accumulate(range(0), initial=7)), [7])
            self.assertEqual(list(itertools.accumulate(range(3), initial=0.5)),
                             [0.5, 0.5, 1.5, 3.5])

    def test_partly_consumed(self):
        for _ in range(N):
            a = itertools.accumulate(range(1, 6))
            self.assertEqual(next(a), 1)
            self.assertEqual(next(a), 3)
            self.assertEqual(list(a), [6, 10, 15])
            self.assertEqual(list(a), [])

    def test_overflow_to_big_ints(self):
        big = 2 ** 62
        r = range(big, big + 4)
        want = [big, 2 * big + 1, 3 * big + 3, 4 * big + 6]
        for _ in range(N):
            self.assertEqual(list(itertools.accumulate(r)), want)

    def test_shared_range_iterator(self):
        for _ in range(N):
            it = iter(range(5))
            next(it)
            acc = itertools.accumulate(it)
            self.assertEqual(list(acc), [1, 3, 6, 10])
            self.assertEqual(list(it), [])


class DictZipRangeTests(unittest.TestCase):
    def test_keys_and_range(self):
        keys = ["a", "b", "c", "d"]
        for _ in range(N):
            self.assertEqual(dict(zip(keys, range(4))),
                             {"a": 0, "b": 1, "c": 2, "d": 3})
            self.assertEqual(dict(zip(keys, range(10, 0, -3))),
                             {"a": 10, "b": 7, "c": 4, "d": 1})
            self.assertEqual(dict(zip(range(3), "xyz")), {0: "x", 1: "y", 2: "z"})
            self.assertEqual(dict(zip(range(0), keys)), {})

    def test_leftovers(self):
        for _ in range(N):
            a, b = iter(["a", "b", "c", "d"]), iter(range(2))
            self.assertEqual(dict(zip(a, b)), {"a": 0, "b": 1})
            # The first source gave one more item before the second ended.
            self.assertEqual(list(a), ["d"])
            self.assertEqual(list(b), [])
            a, b = iter(range(2)), iter(["a", "b", "c"])
            self.assertEqual(dict(zip(a, b)), {0: "a", 1: "b"})
            self.assertEqual(list(a), [])
            self.assertEqual(list(b), ["c"])
            a, b = iter(range(5)), iter(range(100, 103))
            self.assertEqual(dict(zip(a, b)), {0: 100, 1: 101, 2: 102})
            self.assertEqual(list(a), [4])

    def test_repeated_keys(self):
        for _ in range(N):
            self.assertEqual(dict(zip("abab", range(4))), {"a": 2, "b": 3})


class DecimalStrTests(unittest.TestCase):
    def test_plain_forms(self):
        cases = ["1.5", "-0", "0", "0.00", "15", "-2.25", "0.000001",
                 "0.0000001", "123.456", "1E+2", "1.23E+5", "-0.001",
                 "100", "1" * 45, "0." + "1" * 40, "NaN", "-Infinity",
                 "5E-7", "0E-10"]
        for _ in range(N):
            for c in cases:
                d = Decimal(c)
                self.assertEqual(str(d), d.__str__())
        self.assertEqual(str(Decimal("0.000001")), "0.000001")
        self.assertEqual(str(Decimal("0.0000001")), "1E-7")
        self.assertEqual(str(Decimal("0.00")), "0.00")
        self.assertEqual(str(Decimal("-0")), "-0")
        self.assertEqual(str(Decimal("1E+2")), "1E+2")
        self.assertEqual(str(Decimal("0E-10")), "0E-10")

    def test_capitals_context(self):
        with decimal.localcontext() as ctx:
            ctx.capitals = 0
            for _ in range(N):
                self.assertEqual(str(Decimal("1.5")), "1.5")
                self.assertEqual(str(Decimal("1E+2")), "1e+2")

    def test_arithmetic_results(self):
        a, b = Decimal("1.5"), Decimal("2.25")
        for _ in range(N):
            self.assertEqual(str(a * b), "3.375")
            self.assertEqual(str(a - b), "-0.75")


class P:
    def __init__(self, x, y):
        self.x = x
        self.y = y


class Slotted:
    __slots__ = ("x", "y")

    def __init__(self, x, y):
        self.x = x
        self.y = y


class WithProp:
    def __init__(self, x):
        self._x = x

    @property
    def x(self):
        return -self._x


class TuplePartKeyTests(unittest.TestCase):
    def test_attr_pairs(self):
        pts = [P(i % 3, -i) for i in range(10)]
        want = sorted(pts, key=lambda p: [p.y, p.x])
        for _ in range(N):
            got = sorted(pts, key=lambda p: (p.y, p.x))
            self.assertEqual([id(p) for p in got], [id(p) for p in want])
        sl = [Slotted(i % 2, i) for i in range(6)]
        for _ in range(N):
            got = sorted(sl, key=lambda p: (p.x, p.y))
            self.assertEqual([(p.x, p.y) for p in got],
                             [(0, 0), (0, 2), (0, 4), (1, 1), (1, 3), (1, 5)])

    def test_index_and_key_parts(self):
        rows = [(1, "b", 3.0), (0, "a", 2.0), (1, "a", 1.0)]
        dicts = [{"a": 2, "b": "x"}, {"a": 1, "b": "y"}, {"a": 2, "b": "a"}]
        for _ in range(N):
            self.assertEqual(sorted(rows, key=lambda t: (t[1], t[0])),
                             [(0, "a", 2.0), (1, "a", 1.0), (1, "b", 3.0)])
            self.assertEqual(sorted(rows, key=lambda t: (t[0], t[-1], t[1])),
                             [(0, "a", 2.0), (1, "a", 1.0), (1, "b", 3.0)])
            self.assertEqual(sorted(dicts, key=lambda r: (r["a"], r["b"])),
                             [{"a": 1, "b": "y"}, {"a": 2, "b": "a"},
                              {"a": 2, "b": "x"}])
            self.assertEqual(min(rows, key=lambda t: (t[2], t[0])), (1, "a", 1.0))
            self.assertEqual(max(rows, key=lambda t: (t[0], t[1], t[2], t[0])),
                             (1, "b", 3.0))

    def test_map_and_comprehension_callbacks(self):
        pts = [P(1, 2), P(3, 4)]
        for _ in range(N):
            self.assertEqual(list(map(lambda p: (p.x, p.y), pts)), [(1, 2), (3, 4)])
            self.assertEqual(list(map(lambda t: (t[1], t[0]), [(1, 2), (3, 4)])),
                             [(2, 1), (4, 3)])

    def test_errors_propagate(self):
        pts = [P(1, 2), object()]
        for _ in range(50):
            with self.assertRaises(AttributeError):
                sorted(pts, key=lambda p: (p.y, p.x))
            with self.assertRaises(IndexError):
                sorted([(1, 2), (3,)], key=lambda t: (t[1], t[0]))
            with self.assertRaises(KeyError):
                sorted([{"a": 1}], key=lambda r: (r["a"], r["b"]))

    def test_property_runs(self):
        objs = [WithProp(1), WithProp(3), WithProp(2)]
        for _ in range(N):
            got = sorted(objs, key=lambda o: (o.x, o._x))
            self.assertEqual([o._x for o in got], [3, 2, 1])

    def test_not_a_part_lambda(self):
        k = 5
        pts = [P(2, 1), P(1, 2)]
        for _ in range(N):
            got = sorted(pts, key=lambda p: (p.x, k))
            self.assertEqual([p.x for p in got], [1, 2])
            got = sorted(pts, key=lambda p: (p.x + 0, p.y))
            self.assertEqual([p.x for p in got], [1, 2])

    def test_mixed_receivers(self):
        items = [P(2, "b"), Slotted(1, "a"), P(1, "c")]
        for _ in range(N):
            got = sorted(items, key=lambda o: (o.x, o.y))
            self.assertEqual([(o.x, o.y) for o in got], [(1, "a"), (1, "c"), (2, "b")])


log = []


class Fin:
    def __init__(self, n):
        self.n = n

    def __del__(self):
        log.append(self.n)


class ChainZipLoopTests(unittest.TestCase):
    def test_chain_of_lists(self):
        for _ in range(N):
            log.clear()
            snaps = []
            for v in itertools.chain([Fin(1), Fin(2)], [Fin(3)], (Fin(4),)):
                snaps.append((v.n, list(log)))
            self.assertEqual(snaps, [(1, []), (2, []), (3, []), (4, [])])
            self.assertEqual(sorted(log), [1, 2, 3])
            del v
            self.assertEqual(sorted(log), [1, 2, 3, 4])

    def test_zip_of_lists(self):
        for _ in range(N):
            log.clear()
            snaps = []
            for p in zip([Fin(1), Fin(2)], [Fin(3), Fin(4), Fin(5)]):
                snaps.append((p[0].n, p[1].n, list(log)))
            self.assertEqual(snaps, [(1, 3, []), (2, 4, [])])
            self.assertEqual(sorted(log), [1, 3, 5])
            del p
            self.assertEqual(sorted(log), [1, 2, 3, 4, 5])

    def test_owner_dropped_mid_loop(self):
        for _ in range(N):
            log.clear()
            x = [Fin(1), Fin(2)]
            seen = []
            for v in itertools.chain(x[:2], x[:2]):
                x = None
                seen.append((v.n, list(log)))
            self.assertEqual(seen, [(1, []), (2, []), (1, []), (2, [])])
            self.assertEqual(log, [1])
            del v
            self.assertEqual(log, [1, 2])
            log.clear()
            x = [Fin(1), Fin(2)]
            seen = []
            for p in zip(x[:], x[:]):
                x = None
                seen.append((p[0].n, list(log)))
            self.assertEqual(seen, [(1, []), (2, [])])
            self.assertEqual(log, [1])
            del p
            self.assertEqual(log, [1, 2])

    def test_shared_items_survive(self):
        ks = [P(i, -i) for i in range(4)]
        tot = 0
        for _ in range(N):
            for a in itertools.chain(ks[:2], ks[2:], ks[:1]):
                tot += a.x
            for a, b in zip(ks[:3], ks[1:]):
                tot += a.x * b.x
            for a, b in zip(ks, ks[:2]):
                tot += a.y + b.y
        self.assertEqual(tot, N * (6 + 8 - 2))
        self.assertEqual([k.x for k in ks], [0, 1, 2, 3])

    def test_chain_switch_keeps_shared_cursor(self):
        for _ in range(N):
            c = itertools.chain([1, 2], (3, 4), [5])
            self.assertEqual([v for v in c], [1, 2, 3, 4, 5])
            self.assertEqual(list(c), [])
            c = itertools.chain([[1], [2]], [], ([3],))
            got = [v for v in c]
            self.assertEqual(got, [[1], [2], [3]])


if __name__ == "__main__":
    unittest.main()
