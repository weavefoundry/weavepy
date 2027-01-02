"""Float methods called in functions evaluated without a frame.

A function such as `def f(x): return x.as_integer_ratio()` runs as a pure
leaf when `x` is a float: the method is the float type's, read off the
unboxed value. These tests check results and the errors a declined
evaluation leaves to the ordinary call (infinities and NaN), under
`map`, `sorted` keys, comprehensions and direct calls, and through
`statistics`, whose `_exact_ratio` catches them.
"""

import math
import statistics
import unittest

N = 3000


def ratio(x):
    return x.as_integer_ratio()


def integral(x):
    return x.is_integer()


def hexed(x):
    return x.hex()


def guarded(x):
    try:
        return x.as_integer_ratio()
    except (OverflowError, ValueError):
        return (x, None)


class LeafFloatMethodTests(unittest.TestCase):
    def test_map_ratio(self):
        xs = [float(i) / 4 for i in range(40)]
        expect = [x.as_integer_ratio() for x in xs]
        for _ in range(N // 40 + 2):
            self.assertEqual(list(map(ratio, xs)), expect)
        total = 0
        for _ in range(N // 40 + 2):
            for n, d in map(ratio, xs):
                total += n * d
        self.assertEqual(total, sum(n * d for n, d in expect) * (N // 40 + 2))

    def test_predicates_and_hex(self):
        xs = [0.5, 1.0, -2.0, 3.25, 1e300, -0.0]
        for _ in range(N // 6):
            self.assertEqual(list(map(integral, xs)), [x.is_integer() for x in xs])
            self.assertEqual(list(map(hexed, xs)), [x.hex() for x in xs])
        self.assertEqual(sorted(xs, key=integral), sorted(xs, key=lambda x: x.is_integer()))

    def test_errors_after_warm_up(self):
        for _ in range(N):
            ratio(2.5)
        with self.assertRaises(OverflowError):
            ratio(math.inf)
        with self.assertRaises(ValueError):
            ratio(math.nan)
        with self.assertRaises(OverflowError):
            list(map(ratio, [1.0, 2.0, -math.inf]))
        self.assertEqual(ratio(0.75), (3, 4))

    def test_errors_caught(self):
        xs = [1.0, math.inf, 2.5]
        for _ in range(N // 3):
            got = list(map(guarded, xs))
            self.assertEqual(got[0], (1, 1))
            self.assertEqual(got[1], (math.inf, None))
            self.assertEqual(got[2], (5, 2))

    def test_mixed_receivers(self):
        xs = [1.5, 2, True, 0.25]
        for _ in range(N // 4):
            self.assertEqual(list(map(ratio, xs)), [(3, 2), (2, 1), (1, 1), (1, 4)])

    def test_float_subclass(self):
        class F(float):
            def as_integer_ratio(self):
                return ("sub", float(self))

        for _ in range(N):
            ratio(0.5)
        self.assertEqual(ratio(F(0.5)), ("sub", 0.5))
        self.assertEqual(list(map(ratio, [0.5, F(1.0)])), [(1, 2), ("sub", 1.0)])

    def test_statistics(self):
        data = [float(i) for i in range(50)]
        for _ in range(200):
            self.assertEqual(statistics.mean(data), 24.5)
            self.assertEqual(statistics.fmean(data), 24.5)
        self.assertEqual(statistics.mean([1.0, 2.5, 4.0]), 2.5)
        with self.assertRaises(statistics.StatisticsError):
            statistics.mean([])
        self.assertTrue(math.isinf(statistics.mean([1.0, math.inf])))
        self.assertTrue(math.isnan(statistics.mean([1.0, math.nan])))


if __name__ == "__main__":
    unittest.main()
