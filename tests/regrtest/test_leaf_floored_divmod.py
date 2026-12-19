"""Floor division and modulo of machine ints in hot pure functions.

Sort keys and small pure helpers run in compiled leaf plans and the
interpreter's leaf int path. Both must floor toward negative infinity
for every sign combination, raise ZeroDivisionError for a zero divisor,
and promote -2**63 // -1 to a big int.
"""

import unittest

MIN = -(2**63)
PAIRS = [
    (7, 3), (-7, 3), (7, -3), (-7, -3),
    (6, 3), (-6, 3), (6, -3), (-6, -3),
    (0, 5), (0, -5), (1, 2**62), (-1, 2**62),
    (MIN, 1), (MIN, -2), (MIN, 3), (2**63 - 1, -7),
]


def fdiv(a, b):
    return a // b


def fmod(a, b):
    return a % b


def neg_mod3(x):
    return -x % 3


class LeafFlooredDivMod(unittest.TestCase):
    def test_sign_combinations(self):
        want = [(a // b, a % b) for a, b in PAIRS]
        for _ in range(3000):
            got = [(fdiv(a, b), fmod(a, b)) for a, b in PAIRS]
            self.assertEqual(got, want)
        for (a, b), (q, r) in zip(PAIRS, want):
            self.assertEqual(q * b + r, a)
            if r:
                self.assertEqual(r < 0, b < 0)

    def test_min_over_minus_one(self):
        for _ in range(3000):
            self.assertEqual(fdiv(MIN, -1), 2**63)
            self.assertEqual(fmod(MIN, -1), 0)

    def test_zero_divisor(self):
        for _ in range(3000):
            self.assertEqual(fdiv(9, 4), 2)
        with self.assertRaises(ZeroDivisionError):
            fdiv(9, 0)
        with self.assertRaises(ZeroDivisionError):
            fmod(-9, 0)

    def test_sort_keys(self):
        data = list(range(-50, 50))
        want_pair = sorted(data, key=lambda x: (x % 3 if x >= 0 else -((-x) % 3) % 3, x))
        for _ in range(300):
            self.assertEqual(sorted(data, key=lambda x: (-x % 3, x)),
                             sorted(data, key=lambda x: ((3 - x % 3) % 3, x)))
            self.assertEqual(sorted(data, key=lambda x: (x % 3, x)), want_pair)
            self.assertEqual(sorted(data, key=neg_mod3)[:5], [-48, -45, -42, -39, -36])
            self.assertEqual(sorted(data, key=lambda x: (x // -4, x))[:3], [49, 45, 46])


if __name__ == "__main__":
    unittest.main()
