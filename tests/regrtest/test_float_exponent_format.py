"""Exponent-form float formatting (`format(x, '.Ne')`, `'%.Ne'`, `E`) is
correctly rounded.

Most values are rounded from their shortest digits; the result must
equal the exact binary value rounded half to even, for values whose
shortest digits are shorter or longer than the precision, ties in those
digits, carries into a new power of ten, and subnormal and extreme
values.
"""

import random
import struct
import unittest
from fractions import Fraction


def reference(x, prec, upper=False):
    if x == 0:
        mant, exp = "0" + ("." + "0" * prec if prec else ""), 0
    else:
        q = Fraction(abs(x))
        exp = len(str(int(q))) - 1 if q >= 1 else -len(str(int(1 / q)))
        # (The exponent with 10**exp <= q < 10**(exp + 1).)
        while Fraction(10) ** exp > q:
            exp -= 1
        while Fraction(10) ** (exp + 1) <= q:
            exp += 1
        n = round(q / Fraction(10) ** (exp - prec))  # half to even
        if n == 10 ** (prec + 1):
            n //= 10
            exp += 1
        d = str(n)
        mant = d[0] + ("." + d[1:] if prec else "")
    neg = x < 0 or (x == 0 and str(x).startswith("-"))
    s = ("-" if neg else "") + mant + "e" + ("-" if exp < 0 else "+") + str(abs(exp)).rjust(2, "0")
    return s.upper() if upper else s


def values():
    r = random.Random(11)
    vals = [0.0, -0.0, 0.5, 1.5, 2.5, 0.125, 0.375, 3.14159, 2.675, 1.005, 9.9995,
            9.5, 99.5, 0.95, 9.999999999999999, 1e22, 1e23, 5e-324, 2.2250738585072014e-308,
            1.7976931348623157e308, 123456789.0, 1234.5678, 0.1, 0.2, 0.30000000000000004,
            1 / 3, 2 / 3, 100.0, 1e-7, 6.02214076e23, 1.25e-5]
    vals += [r.uniform(-1e6, 1e6) for _ in range(1500)]
    vals += [r.uniform(1, 10) * float("1e%d" % r.randint(-30, 30)) for _ in range(1500)]
    # (Short decimals: their shortest digits are fewer than many
    # precisions ask for, and some end on a tie.)
    vals += [float("%d.%de%d" % (r.randint(0, 99), r.randint(0, 999), r.randint(-10, 10)))
             for _ in range(1500)]
    for _ in range(1500):
        v = struct.unpack("<d", struct.pack("<Q", r.getrandbits(64)))[0]
        if v == v and v not in (float("inf"), float("-inf")):
            vals.append(v)
    return vals


class ExponentFormatTest(unittest.TestCase):
    def test_against_exact_rounding(self):
        bad = []
        for x in values():
            for prec in (0, 1, 2, 3, 4, 6, 9, 12, 14, 15, 16, 17, 20):
                got = format(x, ".%de" % prec)
                want = reference(x, prec)
                if got != want:
                    bad.append((x, prec, got, want))
        self.assertEqual(bad[:10], [])

    def test_forms(self):
        for x in (3.14159, -0.000123456, 9.9996, 0.125, 1e100):
            for prec in (0, 3, 8):
                want = reference(x, prec)
                self.assertEqual(format(x, ".%de" % prec), want)
                self.assertEqual("%.*e" % (prec, x), want)
                self.assertEqual(format(x, ".%dE" % prec), reference(x, prec, True))
                self.assertEqual(f"{x:.{prec}e}", want)
        self.assertEqual(format(3.14159, "e"), "3.141590e+00")
        self.assertEqual(format(3.14159, "#.0e"), "3.e+00")
        self.assertEqual(format(-3.14159, "+12.2e"), "   -3.14e+00")
        self.assertEqual(format(9.9996, ".3e"), "1.000e+01")
        self.assertEqual(format(0.125, ".1e"), "1.2e-01")
        self.assertEqual(format(0.375, ".1e"), "3.8e-01")


if __name__ == "__main__":
    unittest.main()
