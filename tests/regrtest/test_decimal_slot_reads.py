"""Reads of `Decimal`'s slot members (`_sign`, `_int`, `_exp`,
`_is_special`) at one site over values built by Python code and values
the natives built, whose storage takes another form: the members are set
in both, so no read may raise as if one were unset.  (CPython's C
`decimal` has no such fields; only the signal test runs there.)"""

import decimal
import unittest
from decimal import Decimal


def fields(d):
    return (d._sign, d._int, d._exp, d._is_special)


class DecimalSlotReads(unittest.TestCase):
    @unittest.skipUnless(hasattr(Decimal(1), "_sign"),
                         "a decimal without Python-level fields (CPython's C one)")
    def test_mixed_sources(self):
        ctx = decimal.Context(prec=9, Emin=-20, Emax=20, traps=[])
        with decimal.localcontext(ctx):
            a = Decimal("7E+50")
            built = [Decimal("1.5"), Decimal(-3), Decimal("NaN"), a]
            native = [-Decimal("1.5"), Decimal("2") ** 3, -a, a * a,
                      Decimal("1") / 3]
            want = {
                str(d): (d.is_signed(), d.is_nan() or d.is_infinite())
                for d in built + native
            }
            for _ in range(400):
                for d in built + native:
                    sign, _, _, special = fields(d)
                    self.assertEqual((bool(sign), special), want[str(d)])

    def test_overflow_signals(self):
        ctx = decimal.Context(prec=9, Emin=-20, Emax=20, traps=[])
        with decimal.localcontext(ctx):
            for _ in range(300):
                a = Decimal("7E+50")
                self.assertEqual(str(-a), "-Infinity")
                self.assertEqual(str(a ** 2), "Infinity")
                self.assertEqual(str((-a) ** 5), "-Infinity")


if __name__ == "__main__":
    unittest.main()
