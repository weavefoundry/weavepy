"""In-place operators on Decimal, datetime, date and timedelta values in
hot loops (each tier), with subclasses that define in-place methods."""

import datetime
import decimal
import unittest
from decimal import Decimal

N = 3000


class MyDec(Decimal):
    def __iadd__(self, o):
        return "iadd"


class MyTd(datetime.timedelta):
    def __isub__(self, o):
        return "isub"


class NativeInplaceTest(unittest.TestCase):
    def test_decimal_loop(self):
        s = Decimal(0)
        r = Decimal("0.01")
        for i in range(N):
            s += r
            s -= Decimal("0.005")
        self.assertEqual(s, Decimal("15.000"))
        p = Decimal(1)
        for i in range(30):
            p *= Decimal("1.5")
            p /= Decimal(3)
        self.assertEqual(p, Decimal("0.5") ** 30)
        q = Decimal(100)
        for i in range(N):
            q //= 1
            q %= Decimal(1000)
            q **= 1
        self.assertEqual(q, Decimal(100))

    def test_decimal_context(self):
        with decimal.localcontext() as ctx:
            ctx.prec = 3
            s = Decimal(0)
            for i in range(N):
                s += Decimal("1.111")
            self.assertEqual(s, Decimal("1.00E+3"))
            ctx.traps[decimal.DivisionByZero] = True
            z = Decimal(1)
            with self.assertRaises(decimal.DivisionByZero):
                for i in range(N):
                    z /= Decimal(0)

    def test_dates(self):
        d = datetime.date(2020, 1, 1)
        t = datetime.datetime(2020, 1, 1, 12)
        span = datetime.timedelta(0)
        for i in range(N):
            d += datetime.timedelta(days=1)
            t -= datetime.timedelta(seconds=1)
            span += datetime.timedelta(minutes=1)
            span *= 1
        self.assertEqual(d, datetime.date(2028, 3, 19))
        self.assertEqual(t, datetime.datetime(2020, 1, 1, 11, 10))
        self.assertEqual(span, datetime.timedelta(minutes=N))

    def test_subclass_inplace_methods(self):
        for i in range(N):
            m = MyDec(1)
            m += Decimal(1)
            self.assertEqual(m, "iadd")
            m2 = MyDec(1)
            m2 -= Decimal(1)
            self.assertEqual(m2, Decimal(0))
            self.assertIs(type(m2), Decimal)
            td = MyTd(days=1)
            td -= datetime.timedelta(days=1)
            self.assertEqual(td, "isub")

    def test_mixed_and_errors(self):
        s = Decimal(1)
        for i in range(N):
            s += 1
        self.assertEqual(s, Decimal(N + 1))
        for i in range(50):
            x = Decimal(1)
            with self.assertRaises(TypeError):
                x += 1.5
            d = datetime.date(2020, 1, 1)
            with self.assertRaises(TypeError):
                d += 1


if __name__ == "__main__":
    unittest.main()
