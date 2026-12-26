"""Operators whose operands are comparisons' results, in functions hot
enough to compile (`a | (a*a*m != n)`, statistics' integer square root):
a `bool` counts as its int value, but `&`, `|` and `^` of two bools stay
a `bool`, and the errors match CPython's."""

import statistics
import unittest


def round_to_odd(a, m, n):
    return a | (a * a * m != n)


def mixed(x, y, z):
    return (
        (x < y) ^ (y < z),
        (x < y) & (y < z),
        (x < y) | (y < z),
        (x < y) + (y < z),
        (x < y) - z,
        z * (x != y),
        (x != y) * 2.5,
        x & (y > z),
        (y > z) << 3,
        z // ((x != y) + 1),
        (x == y) % 2,
    )


def divide_by_comparison(x, y):
    return x / (x > y)


def floor_by_comparison(x, y):
    return x // (x > y)


def with_none(x, y):
    return (x < y) + None


def loop_bools(n):
    # A loop hot enough for the optimizing tier: bools combined with bools
    # stay bools; with ints they count as ints.
    parity = False
    every = True
    some = False
    count = 0
    for i in range(n):
        parity = parity ^ (i % 3 == 0)
        every = every & (i < n)
        some = some | (i == 7)
        count += (i & 1) | (i > 5)
    return parity, every, some, count


def bool_locals(t, u):
    return t ^ u, t & u, t | u, t + u, t ^ True, False | u


class ComparisonOperandTests(unittest.TestCase):
    def test_round_to_odd(self):
        a = 72057594037927935 // 3
        for i in range(3000):
            n = a * a * 3 + (i & 1)
            r = round_to_odd(a, 3, n)
            self.assertEqual(r, a | (i & 1))
            self.assertIs(type(r), int)
            self.assertIs(type(round_to_odd(i, 1, i * i)), int)
            self.assertEqual(round_to_odd(i, 1, i * i), i)

    def test_mixed_shapes(self):
        for i in range(3000):
            x, y, z = i % 3, i % 5, i % 7 + 1
            t, u = x < y, y < z
            expect = (
                t != u,
                t and u,
                t or u,
                int(t) + int(u),
                int(t) - z,
                z * int(x != y),
                int(x != y) * 2.5,
                x & int(y > z),
                int(y > z) << 3,
                z // (int(x != y) + 1),
                int(x == y) % 2,
            )
            got = mixed(x, y, z)
            self.assertEqual(got, expect)
            self.assertEqual(
                [type(v).__name__ for v in got],
                ["bool", "bool", "bool", "int", "int", "int", "float",
                 "int", "int", "int", "int"],
            )

    def test_bool_locals(self):
        for i in range(3000):
            t, u = i % 2 == 0, i % 3 == 0
            got = bool_locals(t, u)
            self.assertEqual(got, (t != u, t and u, t or u, int(t) + int(u),
                                   not t, u))
            self.assertEqual([type(v) for v in got], [bool] * 3 + [int] + [bool] * 2)

    def test_loop_bools(self):
        for n in (0, 5, 10, 20000, 20001):
            parity = sum(1 for i in range(n) if i % 3 == 0) % 2 == 1
            count = sum((i & 1) | (i > 5) for i in range(n))
            got = loop_bools(n)
            self.assertEqual(got, (parity, True, n > 7, count))
            self.assertEqual([type(v) for v in got], [bool, bool, bool, int])

    def test_errors(self):
        for i in range(3000):
            self.assertEqual(divide_by_comparison(i + 1, 0), float(i + 1))
            self.assertEqual(floor_by_comparison(i + 1, 0), i + 1)
        with self.assertRaises(ZeroDivisionError):
            divide_by_comparison(0, 5)
        with self.assertRaises(ZeroDivisionError):
            floor_by_comparison(0, 5)
        with self.assertRaisesRegex(TypeError, "'bool' and 'NoneType'"):
            with_none(1, 2)

    def test_stdev(self):
        data = list(range(10))
        for _ in range(300):
            self.assertEqual(statistics.stdev(data), 3.0276503540974917)
            self.assertEqual(statistics.variance([1, 2, 4]), 2.3333333333333335)


if __name__ == "__main__":
    unittest.main()
