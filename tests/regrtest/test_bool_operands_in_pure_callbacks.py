"""Arithmetic with bool operands in functions that native callers
evaluate as callbacks (sort comparators, map and key functions): a bool
takes part as its int value, two bools' `&`, `|` and `^` stay bools, and
the raising cases still raise."""

import functools
import unittest

N = 3000


def cmp_bool(a, b):
    return (a > b) - (a < b)


def both(a, b):
    return a & b


def either(a, b):
    return a | b


def differ(a, b):
    return a ^ b


def plus(a, b):
    return a + b


def scaled(a):
    return (a > 2) * 2.5


def shifted(a):
    return (a > 0) << 3


def ratio(a, b):
    return (a > 0) / (b > 0)


def power(a):
    return (a > 0) ** -1


def mixed_and(a):
    return (a > 0) & 3


class BoolOperandTests(unittest.TestCase):
    def test_cmp_to_key_sort(self):
        key = functools.cmp_to_key(cmp_bool)
        xs = [5, 3, 8, 1, 9, 2, 7, 3]
        for _ in range(N):
            out = sorted(xs, key=key)
        self.assertEqual(out, sorted(xs))
        self.assertEqual(sorted(xs, key=key, reverse=True), sorted(xs, reverse=True))

    def test_cmp_to_key_strings(self):
        key = functools.cmp_to_key(cmp_bool)
        ws = ["pear", "apple", "fig", "apple"]
        for _ in range(N // 10):
            out = sorted(ws, key=key)
        self.assertEqual(out, ["apple", "apple", "fig", "pear"])

    def test_bitwise_bools_stay_bools(self):
        a = [True, False, True, False] * 4
        b = [True, True, False, False] * 4
        for _ in range(N // 10):
            r_and = list(map(both, a, b))
            r_or = list(map(either, a, b))
            r_xor = list(map(differ, a, b))
        self.assertEqual(r_and[:4], [True, False, False, False])
        self.assertEqual(r_or[:4], [True, True, True, False])
        self.assertEqual(r_xor[:4], [False, True, True, False])
        for r in r_and + r_or + r_xor:
            self.assertIs(type(r), bool)

    def test_bool_with_int(self):
        for _ in range(N // 10):
            r = list(map(mixed_and, [1, -1, 2]))
        self.assertEqual(r, [1, 0, 1])
        for v in r:
            self.assertIs(type(v), int)

    def test_bool_sum_is_int(self):
        for _ in range(N // 10):
            r = list(map(plus, [True, True, False], [True, False, False]))
        self.assertEqual(r, [2, 1, 0])
        for v in r:
            self.assertIs(type(v), int)

    def test_bool_times_float(self):
        for _ in range(N // 10):
            r = list(map(scaled, [1, 3, 5]))
        self.assertEqual(r, [0.0, 2.5, 2.5])
        for v in r:
            self.assertIs(type(v), float)

    def test_bool_shift(self):
        for _ in range(N // 10):
            r = list(map(shifted, [0, 1]))
        self.assertEqual(r, [0, 8])

    def test_division_by_false_raises(self):
        for _ in range(N // 10):
            self.assertEqual(list(map(ratio, [1], [1])), [1.0])
        with self.assertRaises(ZeroDivisionError):
            list(map(ratio, [1], [0]))

    def test_negative_power(self):
        for _ in range(N // 10):
            r = list(map(power, [1]))
        self.assertEqual(r, [1.0])
        self.assertIs(type(r[0]), float)
        with self.assertRaises(ZeroDivisionError):
            list(map(power, [0]))

    def test_key_function(self):
        xs = [3, -1, 4, -1, 5, -9, 2, 6]
        for _ in range(N // 10):
            out = sorted(xs, key=lambda v: (v < 0) - (v > 0))
        self.assertEqual(out, [3, 4, 5, 2, 6, -1, -1, -9])


if __name__ == "__main__":
    unittest.main()
