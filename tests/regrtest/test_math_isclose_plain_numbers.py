"""`math.isclose` of two plain numbers at the default tolerances.

Two floats or ints with no keywords compare at once; infinities, NaNs,
ints too large for a float, other number types and keyword tolerances
must answer as the general path does.
"""

import math
import unittest
from decimal import Decimal
from fractions import Fraction


class IscloseTests(unittest.TestCase):
    def test_plain_pairs(self):
        cases = [
            (1.0, 1.0, True),
            (1.0, 1.0 + 1e-10, True),
            (1.0, 1.0 + 1e-8, False),
            (0.0, 1e-300, False),
            (0.0, 0.0, True),
            (-0.0, 0.0, True),
            (3, 3, True),
            (3, 3.0000000001, True),
            (3, 4, False),
            (10**15, 10**15 + 1, True),
            (2**53, 2**53 + 1, True),
            (-5, 5, False),
        ]
        for _ in range(200):
            for a, b, want in cases:
                self.assertIs(math.isclose(a, b), want, (a, b))
                self.assertIs(math.isclose(b, a), want, (b, a))

    def test_specials(self):
        inf, nan = math.inf, math.nan
        self.assertIs(math.isclose(inf, inf), True)
        self.assertIs(math.isclose(-inf, -inf), True)
        self.assertIs(math.isclose(inf, -inf), False)
        self.assertIs(math.isclose(inf, 1e308), False)
        self.assertIs(math.isclose(nan, nan), False)
        self.assertIs(math.isclose(nan, 1.0), False)
        self.assertIs(math.isclose(1, nan), False)

    def test_big_and_other_numbers(self):
        self.assertIs(math.isclose(10**30, 10**30 + 1), True)
        self.assertIs(math.isclose(10**30, 2 * 10**30), False)
        with self.assertRaises(OverflowError):
            math.isclose(10**400, 1.0)
        self.assertIs(math.isclose(True, 1.0), True)
        self.assertIs(math.isclose(Fraction(1, 3), 1 / 3), True)
        self.assertIs(math.isclose(Decimal("2.5"), 2.5), True)

    def test_keywords_and_errors(self):
        self.assertIs(math.isclose(1.0, 1.1, rel_tol=0.2), True)
        self.assertIs(math.isclose(0.0, 1e-10, abs_tol=1e-9), True)
        self.assertIs(math.isclose(1.0, 1.1, rel_tol=0.01), False)
        with self.assertRaises(ValueError):
            math.isclose(1.0, 1.0, rel_tol=-1)
        with self.assertRaises(TypeError):
            math.isclose(1.0)
        with self.assertRaises(TypeError):
            math.isclose(1.0, 2.0, 3.0)
        with self.assertRaises(TypeError):
            math.isclose("1", 1.0)
        with self.assertRaises(TypeError):
            math.isclose(1.0, 1.0, tol=1)


if __name__ == "__main__":
    unittest.main()
