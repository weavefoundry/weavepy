"""`datetime`, `date`, `time`, `timedelta` and `Decimal` values keep
their native comparison, arithmetic, hash, truth and unary operations
when a builtin asks for them: `sorted`, `max`, `min`, `sum`, `bisect`,
`heapq`, `in`, `list.index`, dict and set keys, `bool`, `abs`, `int`,
`float`, `round`, the `operator` functions. Each gives what the methods
give, and subclasses, special values, contexts and traps still decide."""

import bisect
import decimal
import functools
import heapq
import operator
import unittest
from datetime import date, datetime, time, timedelta, timezone
from decimal import Decimal as D
from fractions import Fraction

N = 200

DTS = [datetime(2024, 1, 1) + timedelta(hours=7 * i % 23, days=i * 5 % 17) for i in range(20)]
DATES = [date(2024, 1, 1 + i * 7 % 28) for i in range(20)]
TDS = [timedelta(seconds=i * 37 % 100) for i in range(20)]
DECS = [D(i * 7 % 13) / 7 for i in range(20)]
TIMES = [time(i * 5 % 24, i * 7 % 60) for i in range(20)]


def by_methods(xs):
    """`xs` sorted by `__lt__` calls alone (an insertion sort)."""
    out = []
    for x in xs:
        i = 0
        while i < len(out) and not x.__lt__(out[i]):
            i += 1
        out.insert(i, x)
    return out


class Ordering(unittest.TestCase):
    def test_sorted_matches_the_methods(self):
        for xs in (DTS, DATES, TDS, DECS, TIMES):
            want = by_methods(xs)
            for _ in range(N):
                got = sorted(xs)
            self.assertEqual(got, want)
            self.assertEqual([id(x) for x in got], [id(x) for x in want])
            self.assertEqual(sorted(xs, reverse=True), want[::-1][:0] + sorted(want, reverse=True))

    def test_max_min(self):
        for xs in (DTS, DATES, TDS, DECS, TIMES):
            want = by_methods(xs)
            for _ in range(N):
                got = (min(xs), max(xs))
            self.assertEqual(got, (want[0], want[-1]))

    def test_tuples_and_keys(self):
        recs = [(d, i) for i, d in enumerate(DTS)]
        for _ in range(N):
            a = sorted(recs)
            b = sorted(recs, key=operator.itemgetter(0))
            c = max(recs, key=lambda r: r[0])
        self.assertEqual([r[0] for r in a], sorted(DTS))
        self.assertEqual([r[0] for r in b], sorted(DTS))
        self.assertEqual(c[0], max(DTS))

    def test_search(self):
        s = sorted(DTS)
        for _ in range(N):
            got = (bisect.bisect_left(s, DTS[3]), DTS[3] in DTS, DTS.index(DTS[15]), DTS.count(DTS[2]),
                   datetime(2030, 1, 1) in DTS, DECS.index(D(0)), D("0.0") in DECS, 0 in DECS)
        self.assertEqual(got[0], s.index(DTS[3]))
        self.assertEqual(got[1:], (True, 15, DTS.count(DTS[2]), False, 0, True, True))

    def test_heap(self):
        for _ in range(N):
            h = []
            for d in DTS[:8]:
                heapq.heappush(h, d)
            out = [heapq.heappop(h) for _ in range(8)]
        self.assertEqual(out, sorted(DTS[:8]))
        self.assertEqual(heapq.nsmallest(3, DECS), sorted(DECS)[:3])

    def test_naive_and_aware_do_not_order(self):
        mixed = [datetime(2024, 1, 1), datetime(2024, 1, 1, tzinfo=timezone.utc)]
        for _ in range(20):
            with self.assertRaises(TypeError):
                sorted(mixed)
            with self.assertRaises(TypeError):
                max(mixed)
            self.assertFalse(mixed[0] in mixed[1:])
            self.assertEqual(mixed.index(mixed[1]), 1)

    def test_unlike_kinds(self):
        for _ in range(20):
            with self.assertRaises(TypeError):
                sorted([date(2024, 1, 1), timedelta(1)])
            with self.assertRaises(TypeError):
                max(D(1), date(2024, 1, 1))
            self.assertFalse(date(2024, 1, 1) == D(1))
            self.assertFalse(date(2024, 1, 1) in [timedelta(1), D(5), 3])
            # (A `datetime` is a `date`, but they never compare equal.)
            self.assertFalse(datetime(2024, 1, 1) == date(2024, 1, 1))
            self.assertNotIn(date(2024, 1, 1), [datetime(2024, 1, 1)])

    def test_subclass_methods_decide(self):
        class Backwards(D):
            def __lt__(self, other):
                return D.__gt__(self, other)

        class Loose(date):
            def __eq__(self, other):
                return True

            __hash__ = date.__hash__

        xs = [Backwards(3), Backwards(1), Backwards(2)]
        for _ in range(N):
            got = sorted(xs)
            found = Loose(2020, 1, 1) in [date(1999, 9, 9)]
        self.assertEqual([int(x) for x in got], [3, 2, 1])
        self.assertTrue(found)


class Arithmetic(unittest.TestCase):
    def test_sum(self):
        for _ in range(N):
            got = (sum(TDS, timedelta()), sum(DECS), sum(DECS, D(0)),
                   functools.reduce(operator.add, TDS), operator.sub(DTS[1], DTS[0]),
                   operator.add(DATES[0], TDS[3]), operator.mul(TDS[3], 2), operator.mul(D(3), D("1.5")))
        total = timedelta()
        for t in TDS:
            total = total.__add__(t)
        dec = D(0)
        for x in DECS:
            dec = dec.__add__(x)
        self.assertEqual(got, (total, dec, dec, total, DTS[1] - DTS[0], DATES[0] + TDS[3], TDS[3] * 2, D("4.5")))

    def test_sum_errors(self):
        for _ in range(20):
            with self.assertRaises(TypeError):
                sum(DATES, date(2024, 1, 1))
            with self.assertRaises(TypeError):
                sum(TDS)
            with self.assertRaises(OverflowError):
                sum([date.max, timedelta(1)][1:], date.max)
            with self.assertRaises(TypeError):
                operator.add(D(1), 1.5)

    def test_context_is_used(self):
        with decimal.localcontext() as ctx:
            ctx.prec = 3
            for _ in range(N):
                got = (sum([D("1.2345"), D("2.3456")]), +D("1.23456"), -D("9.87654"), abs(D("-5.55555")),
                       operator.add(D("1.2345"), D(1)))
        self.assertEqual(got, (D("3.58"), D("1.23"), D("-9.88"), D("5.56"), D("2.23")))
        self.assertEqual(+D("1.23456"), D("1.23456"))

    def test_trapped_conditions_raise(self):
        with decimal.localcontext() as ctx:
            ctx.traps[decimal.Inexact] = True
            ctx.prec = 3
            for _ in range(20):
                with self.assertRaises(decimal.Inexact):
                    sum([D("1.2345"), D("2.3456")])
                with self.assertRaises(decimal.Inexact):
                    +D("1.23456")
                self.assertEqual(sum([D("1.2"), D("2.3")]), D("3.5"))

    def test_unary_and_abs(self):
        td = timedelta(days=-1, seconds=30)
        for _ in range(N):
            got = (-td, +td, abs(td), -D("1.5"), +D("-0"), abs(D("-2.50")), operator.neg(td), operator.pos(D(2)),
                   operator.abs(td))
        self.assertEqual(got, (timedelta(days=1, seconds=-30), td, timedelta(seconds=86370), D("-1.5"), D("0"),
                               D("2.50"), timedelta(days=1, seconds=-30), D(2), timedelta(seconds=86370)))
        self.assertEqual(str(abs(D("-2.50"))), "2.50")
        self.assertEqual(str(-D("0")), "0")
        self.assertTrue((-D("NaN")).is_nan())
        self.assertEqual(-D("Infinity"), D("-Infinity"))
        for _ in range(20):
            with self.assertRaises(TypeError):
                -date(2024, 1, 1)
            with self.assertRaises(TypeError):
                abs(datetime(2024, 1, 1))
            with self.assertRaises(TypeError):
                ~D(1)

    def test_subclass_operator_methods_decide(self):
        class Flipped(timedelta):
            def __neg__(self):
                return "neg"

            def __abs__(self):
                return "abs"

            def __bool__(self):
                return False

            def __add__(self, other):
                return "add"

        f = Flipped(1)
        for _ in range(N):
            got = (-f, abs(f), bool(f), operator.add(f, f), sum([f], f), not f)
        self.assertEqual(got, ("neg", "abs", False, "add", "add", True))


class Truth(unittest.TestCase):
    def test_bool(self):
        for _ in range(N):
            got = (bool(D(0)), bool(D("0.00")), bool(D("-0")), bool(D("0.01")), bool(D("NaN")),
                   bool(timedelta(0)), bool(timedelta(microseconds=1)), bool(date(1, 1, 1)), bool(time(0)),
                   not D(0), not timedelta(1))
        self.assertEqual(got, (False, False, False, True, True, False, True, True, True, True, False))

    def test_conditions(self):
        zeros = picks = 0
        for i in range(N):
            x = D(i % 3)
            t = timedelta(seconds=i % 2)
            if x:
                picks += 1
            if not t:
                zeros += 1
            y = x or D(7)
            z = t and "yes"
        self.assertEqual((picks, zeros), (N - (N + 2) // 3, N // 2))
        self.assertEqual((y, z), (D((N - 1) % 3) or D(7), timedelta(seconds=(N - 1) % 2) and "yes"))
        self.assertEqual([x for x in DECS if x], [x for x in DECS if x != 0])
        self.assertEqual(any(TDS), True)
        self.assertEqual(all(TDS), all(t != timedelta(0) for t in TDS))


class Conversions(unittest.TestCase):
    def test_int_float_round(self):
        x = D("123.456789")
        for _ in range(N):
            got = (int(x), float(x), round(x), round(x, 2), int(D("-7.9")), float(D("0.1")), round(D("2.5")),
                   round(D("3.5")), operator.index(True))
        self.assertEqual(got, (123, 123.456789, 123, D("123.46"), -7, 0.1, 2, 4, 1))
        self.assertIs(type(round(x)), int)
        self.assertIs(type(round(x, 2)), D)

    def test_special_values_raise(self):
        for _ in range(20):
            with self.assertRaises(ValueError):
                int(D("NaN"))
            with self.assertRaises(OverflowError):
                int(D("Infinity"))
            with self.assertRaises(ValueError):
                round(D("NaN"))
            self.assertEqual(float(D("-Infinity")), float("-inf"))
            self.assertNotEqual(float(D("NaN")), float(D("NaN")))
            with self.assertRaises(TypeError):
                int(timedelta(1))
            with self.assertRaises(TypeError):
                float(date(2024, 1, 1))


class Numbers(unittest.TestCase):
    def test_decimal_and_int(self):
        x = D("2.5")
        for _ in range(N):
            got = (x > 2, x < 3, x == 2, x != 2, x >= True, D(3) == 3, D(10**30) == 10**30, x <= -(10**40),
                   max(x, 2, 3), sorted([x, 1, 3, D(2)]), 3 in [D(3)], D(1) == True)
        self.assertEqual(got, (True, True, False, True, True, True, True, False, 3, [1, D(2), x, 3], True, True))

    def test_decimal_and_float(self):
        x = D("2.5")
        with decimal.localcontext() as ctx:
            for _ in range(N):
                ctx.clear_flags()
                got = (x == 2.5, x != 2.5, x == 0.1, D("0.1") == 0.1, x > 2.4, x < 2.4, x <= 2.5, 2.5 in [x])
                flagged = ctx.flags[decimal.FloatOperation]
        self.assertEqual(got, (True, False, False, False, True, False, True, True))
        self.assertTrue(flagged)
        self.assertEqual(x == float("nan"), False)
        self.assertEqual(x < float("inf"), True)
        self.assertEqual(D("Infinity") == float("inf"), True)

    def test_float_trap(self):
        x = D("2.5")
        with decimal.localcontext() as ctx:
            ctx.traps[decimal.FloatOperation] = True
            for _ in range(20):
                ctx.clear_flags()
                # (Equality records the condition without raising.)
                self.assertTrue(x == 2.5)
                self.assertTrue(ctx.flags[decimal.FloatOperation])
                with self.assertRaises(decimal.FloatOperation):
                    x < 2.5
                with self.assertRaises(decimal.FloatOperation):
                    sorted([x, 1.5])
                self.assertEqual(sorted([x, 1, D(0)]), [D(0), 1, x])

    def test_nan_comparisons(self):
        nan = D("NaN")
        for _ in range(20):
            self.assertFalse(nan == nan)
            self.assertTrue(nan != D(1))
            self.assertFalse(nan == 1)
            self.assertFalse(nan == 1.5)
            with self.assertRaises(decimal.InvalidOperation):
                nan < D(1)
            with self.assertRaises(decimal.InvalidOperation):
                D(1) > nan
            with self.assertRaises(decimal.InvalidOperation):
                sorted([D(1), nan])

    def test_other_numbers(self):
        x = D("0.5")
        for _ in range(20):
            self.assertTrue(x == Fraction(1, 2))
            self.assertTrue(x < Fraction(2, 3))
            self.assertFalse(x == "0.5")
            self.assertTrue(x == 0.5 + 0j)
            with self.assertRaises(TypeError):
                x < "1"
            with self.assertRaises(TypeError):
                x < 1j


class Keys(unittest.TestCase):
    def test_decimal_keys(self):
        x = D("123.456789")
        for i in range(N):
            d = {x: 1, D(2): "two"}
            got = (d[x], d[D("123.456789")], d[2], d[D("2.0")], D(2) in d, 2.0 in d, x in {D(1), D(3)},
                   D("3.00") in {D(1), D(3)}, d.get(D(9)), len({D(1): "a", D("1.0"): "b"}),
                   {1: "a", D(1): "b"}, {D(1): "a", 1: "b", True: "c"})
        self.assertEqual(got[:10], (1, 1, "two", "two", True, True, False, True, None, 1))
        self.assertEqual(got[10], {1: "b"})
        self.assertEqual(list(got[10]), [1])
        self.assertIs(type(list(got[10])[0]), int)
        self.assertEqual(list(got[11].items()), [(D(1), "c")])
        self.assertEqual(hash(D(5)), hash(5))
        self.assertEqual(hash(D("0.5")), hash(0.5))
        self.assertEqual(len(set(DECS)), len({str(+x.normalize()) for x in DECS}))

    def test_date_keys(self):
        d1, dt1, td1, t1 = date(2024, 5, 17), datetime(2024, 5, 17, 1, 2, 3), timedelta(1), time(1, 2)
        for i in range(N):
            d = {d1: "d", dt1: "dt", td1: "td", t1: "t"}
            got = (d[date(2024, 5, 17)], d[datetime(2024, 5, 17, 1, 2, 3)], d[timedelta(hours=24)], d[time(1, 2)],
                   date(2024, 5, 18) in d, len({d1: 1, date(2024, 5, 17): 2}), {d1: 1, date(2024, 5, 17): 2}[d1],
                   {date(2024, 1, i % 28 + 1): i}.popitem()[1])
        self.assertEqual(got, ("d", "dt", "td", "t", False, 1, 2, N - 1))
        self.assertEqual(len(set(DATES)), len({d.toordinal() for d in DATES}))
        self.assertEqual(len({d: 1 for d in DTS}), len(set(DTS)))
        aware = datetime(2024, 5, 17, 1, 2, 3, tzinfo=timezone.utc)
        other = aware.astimezone(timezone(timedelta(hours=5)))
        self.assertEqual({aware: 1}[other], 1)
        self.assertNotIn(dt1, {aware: 1})

    def test_unhashable_and_special(self):
        for _ in range(20):
            with self.assertRaises(TypeError):
                {D("sNaN"): 1}
            self.assertEqual(len({D("NaN"): 1, D("NaN"): 2}), 2)
            self.assertEqual(len({D("Infinity"): 1, float("inf"): 2}), 1)

    def test_subclass_hash_decides(self):
        class Odd(D):
            def __hash__(self):
                return 7

            def __eq__(self, other):
                return isinstance(other, Odd)

        for _ in range(N):
            d = {Odd(1): "a", Odd(2): "b"}
            got = (len(d), d[Odd(99)], Odd(5) in d, D(1) in d)
        self.assertEqual(got, (1, "b", True, False))


if __name__ == "__main__":
    unittest.main()
