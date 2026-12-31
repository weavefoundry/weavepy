"""Operators and comparisons between values of different built-in kinds.

Each expression runs often enough to be compiled, and gives the same answer
in every round.
"""

import array
import datetime
import enum
import fractions
import operator
import unittest
from decimal import Decimal, Inexact, localcontext

ROUNDS = 400


class Level(enum.IntEnum):
    LOW = 1
    HIGH = 7


class Number(int):
    pass


class Backwards(int):
    def __add__(self, other):
        return "mine"


def results(source, **names):
    """What `source` gives in each round of a loop: one value, or one error."""
    space = {}
    body = (
        "def run(rounds, {0}):\n"
        "    out = []\n"
        "    for _ in range(rounds):\n"
        "        try:\n"
        "            out.append({1})\n"
        "        except Exception as _err:\n"
        "            out.append(type(_err))\n"
        "    return out\n"
    ).format(", ".join(names) or "_n=0", source)
    exec(body, space)
    return space["run"](ROUNDS, **names)


class Mixed(unittest.TestCase):
    def check(self, source, want, **names):
        got = results(source, **names)
        self.assertEqual(len(got), ROUNDS)
        for v in got:
            self.assertIs(type(v), type(want), source)
            if want != want:
                self.assertNotEqual(v, v)
            else:
                self.assertEqual(v, want, source)


DELTA = datetime.timedelta(days=1, seconds=3)
DAY = datetime.date(2020, 1, 5)
MOMENT = datetime.datetime(2020, 1, 5, 3)


class Dates(Mixed):
    def test_a_delta_and_a_day(self):
        self.check("d + x", datetime.date(2020, 1, 6), d=DELTA, x=DAY)
        self.check("d + x", datetime.datetime(2020, 1, 6, 3, 0, 3), d=DELTA, x=MOMENT)
        self.check("d - x", TypeError, d=DELTA, x=DAY)
        self.check("d - x", TypeError, d=DELTA, x=MOMENT)
        self.check("d + x", OverflowError, d=DELTA, x=datetime.date.max)

    def test_a_day_less_a_moment(self):
        self.check("a - b", TypeError, a=DAY, b=MOMENT)
        self.check("a - b", TypeError, a=MOMENT, b=DAY)

    def test_deltas_with_decimals_and_others(self):
        for x in (DELTA, DAY, MOMENT):
            for y in (Decimal(2), fractions.Fraction(1, 2), Level.HIGH, 1j, "a", None):
                with self.subTest(x=x, y=y):
                    self.check("x + y", TypeError, x=x, y=y)
                    self.check("y + x", TypeError, x=x, y=y)

    def test_multiples(self):
        want = datetime.timedelta(days=3, seconds=9)
        self.check("d * n", want, d=DELTA, n=3)
        self.check("n * d", want, d=DELTA, n=3)
        self.check("n * d", DELTA, d=DELTA, n=True)
        self.check("n * d", datetime.timedelta(days=7, seconds=21), d=DELTA, n=Level.HIGH)
        self.check("n * d", OverflowError, d=DELTA, n=10**10)
        half = datetime.timedelta(seconds=43201, microseconds=500000)
        self.check("d * x", half, d=DELTA, x=0.5)
        self.check("x * d", half, d=DELTA, x=0.5)
        self.check("x * d", -half, d=DELTA, x=-0.5)
        self.check("x * d", datetime.timedelta(0), d=DELTA, x=0.0)
        self.check("x * d", ValueError, d=DELTA, x=float("nan"))
        self.check("x * d", OverflowError, d=DELTA, x=float("inf"))

    def test_quotients(self):
        us = datetime.timedelta(microseconds=1)
        self.check("d / n", datetime.timedelta(seconds=43201, microseconds=500000), d=DELTA, n=2)
        self.check("d / e", 86403.0, d=DELTA, e=datetime.timedelta(seconds=1))
        self.check("d // e", 86403, d=DELTA, e=datetime.timedelta(seconds=1))
        self.check("d // e", -12344, d=-DELTA, e=datetime.timedelta(seconds=7))
        self.check("d % e", datetime.timedelta(seconds=5), d=-DELTA, e=datetime.timedelta(seconds=7))
        self.check("d % e", datetime.timedelta(seconds=-5), d=DELTA, e=datetime.timedelta(seconds=-7))
        self.check("d // n", datetime.timedelta(microseconds=-1), d=-us, n=2)
        for source in ("d / n", "d // n"):
            self.check(source, ZeroDivisionError, d=DELTA, n=0)
        for source in ("d / e", "d // e", "d % e"):
            self.check(source, ZeroDivisionError, d=DELTA, e=datetime.timedelta(0))
        self.check("d / x", ZeroDivisionError, d=DELTA, x=0.0)
        self.check("d // x", TypeError, d=DELTA, x=2.0)
        self.check("d % n", TypeError, d=DELTA, n=2)

    def test_rounding_to_even(self):
        us = datetime.timedelta(microseconds=1)
        for n, d, want in ((1, 2, 0), (3, 2, 2), (5, 2, 2), (-1, 2, 0), (-3, 2, -2), (7, 4, 2), (7, -2, -4), (5, -2, -2)):
            with self.subTest(n=n, d=d):
                self.check("x / d", want * us, x=n * us, d=d)
                self.check("x / d", want * us, x=n * us, d=float(d))
                self.check("x * f", want * us, x=n * us, f=1 / d)
        self.check("x * f", datetime.timedelta(microseconds=100000), x=datetime.timedelta(seconds=1), f=0.1)
        self.check("x / f", datetime.timedelta(seconds=10), x=datetime.timedelta(seconds=1), f=0.1)
        self.check("x * f", datetime.timedelta(0), x=datetime.timedelta.max, f=5e-324)
        self.check("x / y", 1.0, x=datetime.timedelta.max, y=datetime.timedelta.max)

    def test_equality_with_other_kinds(self):
        others = [DELTA, DAY, datetime.time(3), 1, 2.5, 10**30, True, 1j, None, "a", b"a",
                  (1,), Decimal(1), Level.LOW, fractions.Fraction(1, 3), array.array("b", b"a")]
        for x in (DELTA, DAY, datetime.time(3), datetime.datetime(2021, 1, 1)):
            for y in others:
                same = type(x) is type(y)
                with self.subTest(x=x, y=y):
                    self.check("x == y", same, x=x, y=y)
                    self.check("y == x", same, x=x, y=y)
                    self.check("x != y", not same, x=x, y=y)
                    self.check("x in (y, y)", same, x=x, y=y)
                    if not same:
                        self.check("x < y", TypeError, x=x, y=y)


class Decimals(Mixed):
    def test_a_number_on_the_left(self):
        d = Decimal("1.25")
        for seven in (7, Level.HIGH, Number(7)):
            with self.subTest(seven=seven):
                self.check("n + d", Decimal("8.25"), n=seven, d=d)
                self.check("n - d", Decimal("5.75"), n=seven, d=d)
                self.check("n * d", Decimal("8.75"), n=seven, d=d)
                self.check("n / d", Decimal("5.6"), n=seven, d=d)
                self.check("n // d", Decimal(5), n=seven, d=d)
                self.check("n % d", Decimal("0.75"), n=seven, d=d)
                self.check("n ** d", Decimal(7) ** d, n=seven, d=d)
                self.check("d + n", Decimal("8.25"), n=seven, d=d)
                self.check("d - n", Decimal("-5.75"), n=seven, d=d)
                self.check("d < n", True, n=seven, d=d)
                self.check("n < d", False, n=seven, d=d)
                self.check("n > d", True, n=seven, d=d)
                self.check("n <= d", False, n=seven, d=d)
                self.check("n >= d", True, n=seven, d=d)
                self.check("n == d", False, n=seven, d=d)
                self.check("n == d", True, n=seven, d=Decimal(7))
        self.check("n + d", "mine", n=Backwards(1), d=d)
        self.check("n - d", Decimal(10) ** 30 - d, n=10**30, d=d)
        self.check("n - d", Decimal("-0.25"), n=True, d=d)

    def test_floats(self):
        d = Decimal("1.25")
        for source in ("x + d", "d + x", "x * d", "x / d"):
            self.check(source, TypeError, x=2.0, d=d)
        self.check("x == d", True, x=1.25, d=d)
        self.check("x < d", True, x=1.0, d=d)
        self.check("d < x", False, x=1.0, d=d)
        self.check("x != d", True, x=float("nan"), d=d)
        self.check("x < d", False, x=float("inf"), d=d)
        self.check("x < d", True, x=float("-inf"), d=d)

    def test_other_kinds(self):
        d = Decimal("1.25")
        self.check("d == f", True, d=d, f=fractions.Fraction(5, 4))
        self.check("f == d", True, d=d, f=fractions.Fraction(5, 4))
        self.check("f < d", False, d=d, f=fractions.Fraction(5, 4))
        self.check("c == d", True, d=d, c=1.25 + 0j)
        self.check("c == d", False, d=d, c=1.25 + 1j)
        for other in ("a", None, (1,), b"a", [1], DELTA):
            self.check("d == o", False, d=d, o=other)
            self.check("d != o", True, d=d, o=other)
            self.check("d < o", TypeError, d=d, o=other)

    def test_the_context(self):
        with localcontext() as ctx:
            ctx.prec = 3
            self.check("n / d", Decimal("0.333"), n=1, d=Decimal(3))
            ctx.traps[Inexact] = True
            self.check("n / d", Inexact, n=1, d=Decimal(3))
        self.check("n / d", ZeroDivisionError, n=1, d=0)

    def test_reduced(self):
        xs = [Decimal("0.1")] * 3
        self.assertEqual(sum(xs, 1), Decimal("1.3"))
        self.assertEqual(max([1, Decimal(3), 2.5]), 3)
        self.assertEqual(sorted([3, Decimal(1), 2.5]), [1, 2.5, 3])
        self.assertEqual(operator.sub(1, Decimal("0.5")), Decimal("0.5"))


class BigInts(Mixed):
    def test_with_floats(self):
        n = 10**30
        self.check("n + x", 1e30, n=n, x=1.5)
        self.check("x - n", -1e30, n=n, x=1.5)
        self.check("n * x", 1e30 * 1.5, n=n, x=1.5)
        self.check("n / x", 1e30 / 1.5, n=n, x=1.5)
        self.check("x / n", 1.5e-30, n=n, x=1.5)
        self.check("n / x", ZeroDivisionError, n=n, x=0.0)
        self.check("n + x", OverflowError, n=10**400, x=1.5)
        self.check("n < x", False, n=n, x=1.5)
        self.check("x < n", True, n=n, x=1.5)
        self.check("n == x", False, n=n, x=1e30)
        self.check("n == x", True, n=2**100, x=2.0**100)
        self.check("n < x", True, n=10**400, x=float("inf"))
        self.check("n == x", False, n=n, x=float("nan"))
        self.check("n < x", False, n=n, x=float("nan"))

    def test_with_bools_and_complex(self):
        n = 10**30
        self.check("n + b", n + 1, n=n, b=True)
        self.check("b - n", 1 - n, n=n, b=True)
        self.check("n * b", 0, n=n, b=False)
        self.check("n == b", False, n=n, b=True)
        self.check("n > b", True, n=n, b=True)
        self.check("c + b", 2 + 2j, c=1 + 2j, b=True)
        self.check("b * c", 0j, c=1 + 2j, b=False)
        self.check("n == c", True, n=2**100, c=complex(2.0**100))
        self.check("n == c", False, n=2**100, c=complex(2.0**100, 1))


class Unrelated(Mixed):
    def test_equality(self):
        def f():
            pass

        values = [1, 2.5, 1j, "a", b"a", bytearray(b"b"), (1,), [1], {1: 2}, {3}, frozenset([4]),
                  None, range(3), slice(1, 2), int, len, f, [].append, array.array("i", [1]),
                  memoryview(b"c"), object(), Ellipsis, Decimal(9), DAY, iter([])]
        for i, x in enumerate(values):
            for k, y in enumerate(values):
                with self.subTest(x=x, y=y):
                    self.check("x == y", i == k, x=x, y=y)
                    self.check("x != y", i != k, x=x, y=y)

    def test_buffers(self):
        a = array.array("b", b"ab")
        self.check("x == y", True, x=memoryview(b"ab"), y=b"ab")
        self.check("x == y", True, x=b"ab", y=memoryview(b"ab"))
        self.check("x == y", True, x=memoryview(b"ab"), y=bytearray(b"ab"))
        self.check("x == y", False, x=memoryview(b"ab"), y=b"ac")
        self.check("x == y", True, x=memoryview(a), y=a)
        self.check("x == y", False, x=a, y=b"ab")
        self.check("x == y", True, x=a, y=array.array("i", [97, 98]))


if __name__ == "__main__":
    unittest.main()
