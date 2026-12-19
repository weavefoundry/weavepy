"""The `Decimal` and `Context` methods that run natively past the
arithmetic operators.

`remainder_near`, `scaleb`, `shift`, `rotate`, the logical operations,
`next_plus`, `next_minus`, `next_toward`, `logb`, `number_class`,
`compare_total`, `compare_total_mag`, `max_mag`, `min_mag`, `radix`,
`exp`, `ln` and `log10` each have a native half for finite operands of
the exact class, as does the constructor for a `(sign, digits, exponent)`
tuple; the Python methods keep the special values, the errors and the
subclasses. `abs`, `round`, `divmod` and the unary operators reach a
natively served value's method through a per-class cache. These tests
pin a table of results, two digests over a few thousand generated
operands (taken from CPython's C implementation), the error cases, and
the hot-loop forms.
"""

import datetime
import decimal
import hashlib
import inspect
import unittest
from decimal import Context, Decimal

D = Decimal
N = 3000

TABLE = [
        ("D('10').remainder_near(D('6'), c)", "Decimal('-2')"),
        ("D('2.1').remainder_near(D('3'), c)", "Decimal('-0.9')"),
        ("c.remainder_near(D('-10'), 6)", "Decimal('2')"),
        ("D('7.50').scaleb(3, c)", "Decimal('7.50E+3')"),
        ("c.scaleb(D('7.50'), -2)", "Decimal('0.0750')"),
        ("D('34').shift(8, c)", "Decimal('400000000')"),
        ("D('12').shift(-1, c)", "Decimal('1')"),
        ("c.shift(D('123456789'), 2)", "Decimal('345678900')"),
        ("D('34').rotate(8, c)", "Decimal('400000003')"),
        ("D('123456789').rotate(-2, c)", "Decimal('891234567')"),
        ("c.rotate(D('12'), 9)", "Decimal('12')"),
        ("D('1010').logical_and(D('1100'), c)", "Decimal('1000')"),
        ("D('1010').logical_or(D('1100'), c)", "Decimal('1110')"),
        ("D('1010').logical_xor(D('1100'), c)", "Decimal('110')"),
        ("D('101').logical_invert(c)", "Decimal('111111010')"),
        ("c.logical_invert(D('0'))", "Decimal('111111111')"),
        ("D('1').next_plus(c)", "Decimal('1.00000001')"),
        ("D('1').next_minus(c)", "Decimal('0.999999999')"),
        ("D('-1E-1007').next_plus(c)", "Decimal('-9.99999999E-1008')"),
        ("c.next_minus(D('1.00000003'))", "Decimal('1.00000002')"),
        ("D('2').next_toward(D('1'), c)", "Decimal('1.99999999')"),
        ("D('2').next_toward(D('3'), c)", "Decimal('2.00000001')"),
        ("D('2').next_toward(D('-2.00'), c)", "Decimal('1.99999999')"),
        ("c.next_toward(D('0'), D('1'))", "Decimal('1E-1000007')"),
        ("D('250').logb(c)", "Decimal('2')"),
        ("D('0.03').logb(c)", "Decimal('-2')"),
        ("c.logb(D('2.50'))", "Decimal('0')"),
        ("D('2.50').number_class(c)", "'+Normal'"),
        ("D('-0').number_class(c)", "'-Zero'"),
        ("D('1E-999999').number_class(c)", "'+Normal'"),
        ("c.number_class(D('-1E-1000005'))", "'-Subnormal'"),
        ("D('12.30').compare_total(D('12.3'))", "Decimal('-1')"),
        ("D('12.3').compare_total(D('12.300'))", "Decimal('1')"),
        ("D('-127').compare_total(D('12'))", "Decimal('-1')"),
        ("D('-12.30').compare_total_mag(D('12.3'))", "Decimal('-1')"),
        ("c.compare_total(D('12.30'), D('12.30'))", "Decimal('0')"),
        ("D('1').max_mag(D('-2'), c)", "Decimal('-2')"),
        ("D('-7').max_mag(D('7'), c)", "Decimal('7')"),
        ("D('1').min_mag(D('-2'), c)", "Decimal('1')"),
        ("c.min_mag(D('-3'), D('3'))", "Decimal('-3')"),
        ("D('5').radix()", "Decimal('10')"),
        ('c.radix()', "Decimal('10')"),
        ("D('1').exp(c)", "Decimal('2.71828183')"),
        ("D('-1').exp(c)", "Decimal('0.367879441')"),
        ("D('0.693147181').exp(c)", "Decimal('2.00000000')"),
        ("c.exp(D('1E-12'))", "Decimal('1.00000000')"),
        ("D('2').ln(c)", "Decimal('0.693147181')"),
        ("D('10').ln(c)", "Decimal('2.30258509')"),
        ("D('1.000').ln(c)", "Decimal('0')"),
        ("c.ln(D('0.5'))", "Decimal('-0.693147181')"),
        ("D('2').log10(c)", "Decimal('0.301029996')"),
        ("D('1000').log10(c)", "Decimal('3')"),
        ("D('0.001').log10(c)", "Decimal('-3')"),
        ("c.log10(D('70'))", "Decimal('1.84509804')"),
        ('D((0, (3, 1, 4), -2))', "Decimal('3.14')"),
        ('D((1, [0, 0, 7], 3))', "Decimal('-7E+3')"),
        ('D((0, (), 5))', "Decimal('0E+5')"),
        ('D((0, (1, True), 0))', "Decimal('11')"),
        ("abs(D('-3.5'))", "Decimal('3.5')"),
        ("round(D('2.675'), 2)", "Decimal('2.68')"),
        ("round(D('2.5'))", '2'),
        ('divmod(D(7), D(2))', "(Decimal('3'), Decimal('1'))"),
        ("divmod(D('7.5'), 2)", "(Decimal('3'), Decimal('1.5'))"),
        ("-D('0')", "Decimal('0')"),
        ("+D('-0')", "Decimal('0')"),
]

SIGNALS = [
    decimal.Inexact,
    decimal.Rounded,
    decimal.Subnormal,
    decimal.Underflow,
    decimal.Clamped,
    decimal.Overflow,
    decimal.InvalidOperation,
    decimal.DivisionByZero,
]
ROUNDINGS = [
    decimal.ROUND_HALF_EVEN,
    decimal.ROUND_DOWN,
    decimal.ROUND_UP,
    decimal.ROUND_CEILING,
    decimal.ROUND_FLOOR,
    decimal.ROUND_HALF_UP,
    decimal.ROUND_HALF_DOWN,
    decimal.ROUND_05UP,
]
BINARY = [
    "remainder_near",
    "scaleb",
    "rotate",
    "shift",
    "logical_and",
    "logical_or",
    "logical_xor",
    "next_toward",
    "compare_total",
    "compare_total_mag",
    "max_mag",
    "min_mag",
]
UNARY = ["logical_invert", "next_plus", "next_minus", "logb", "number_class"]


class Lcg:
    def __init__(self, seed):
        self.state = seed

    def __call__(self):
        self.state = (self.state * 6364136223846793005 + 1442695040888963407) & (2**64 - 1)
        return self.state >> 11


def flags(c):
    return "".join("1" if c.flags[s] else "0" for s in SIGNALS)


def attempt(f):
    try:
        return repr(f())
    except Exception as e:
        return type(e).__name__


class Table(unittest.TestCase):
    def test_table(self):
        c = Context(prec=9, traps=[])
        for source, expected in TABLE:
            with self.subTest(source):
                self.assertEqual(repr(eval(source, {"D": D, "c": c})), expected)

    def test_results_are_exact_decimals(self):
        class Sub(Decimal):
            pass

        s = Sub("101")
        for r in (
            s.next_plus(),
            s.max_mag(Sub(-5)),
            s.logical_and(Sub("110")),
            s.exp(),
            s.ln(),
            s.log10(),
            s.scaleb(1),
            abs(Sub(-2)),
            -Sub(2),
            round(Sub("1.25"), 1),
        ):
            self.assertIs(type(r), Decimal)
        self.assertEqual(divmod(D(7), Sub(2)), (3, 1))
        self.assertEqual(s.compare_total(Sub("101.0")), 1)

    def test_errors_and_specials(self):
        c = Context(prec=9, traps=[decimal.InvalidOperation, decimal.DivisionByZero])
        for f in (
            lambda: D(1).remainder_near(D(0), c),
            lambda: D(1).scaleb(D("1.5"), c),
            lambda: D(1).shift(10, c),
            lambda: D(1).rotate(-10, c),
            lambda: D(2).logical_and(D(1), c),
            lambda: D("-1").logical_invert(c),
            lambda: D(-1).ln(c),
            lambda: D(-1).log10(c),
            lambda: D("sNaN").next_plus(c),
        ):
            with self.assertRaises(decimal.InvalidOperation):
                f()
        with self.assertRaises(decimal.DivisionByZero):
            D(0).logb(c)
        for f in (
            lambda: D(1).remainder_near(1.5),
            lambda: D(1).scaleb("1"),
            lambda: D(1).max_mag(None),
            lambda: D(1).compare_total(2.0),
            lambda: divmod(D(1), 1.5),
            lambda: round(D(1), "x"),
        ):
            with self.assertRaises(TypeError):
                f()
        quiet = Context(prec=9, traps=[])
        self.assertEqual(repr(D("NaN").next_plus(quiet)), "Decimal('NaN')")
        self.assertEqual(repr(D("Infinity").next_minus(quiet)), "Decimal('9.99999999E+999999')")
        self.assertEqual(repr(D("-Infinity").exp(quiet)), "Decimal('0')")
        self.assertEqual(repr(D(0).ln(quiet)), "Decimal('-Infinity')")
        self.assertEqual(repr(D("Infinity").log10(quiet)), "Decimal('Infinity')")
        self.assertEqual(repr(D(0).exp(quiet)), "Decimal('1')")
        self.assertEqual(D("Infinity").number_class(quiet), "+Infinity")
        self.assertEqual(repr(D("NaN").max_mag(D(1), quiet)), "Decimal('1')")
        self.assertEqual(repr(D("Infinity").compare_total(D("NaN"))), "Decimal('-1')")

    def test_tuple_construction_errors(self):
        for bad, exc in (
            ((2, (1,), 0), ValueError),
            ((0, (10,), 0), ValueError),
            ((0, (1,), 1.5), ValueError),
            ((0, (1,)), ValueError),
            ((0, (1,), 10**30), OverflowError),
            ((0, (-1,), 0), ValueError),
            (("0", (1,), 0), ValueError),
        ):
            with self.assertRaises(exc, msg=bad):
                D(bad)
        self.assertEqual(repr(D((0, (1, 2), "F"))), "Decimal('Infinity')")
        self.assertEqual(repr(D((1, (), "n"))), "Decimal('-NaN')")
        self.assertEqual(repr(D((0, (0, 0, 7), 2))), "Decimal('7E+2')")
        self.assertEqual(D(list((0, (1, 5), -1))), D("1.5"))
        total = 0
        for i in range(N):
            total += D((i % 2, (i % 10, 5), -1))
        self.assertEqual(total, sum((-1) ** (i % 2) * D("%d.5" % (i % 10)) for i in range(N)))

    def test_signatures(self):
        self.assertEqual(str(inspect.signature(Decimal.exp)), "(self, /, context=None)")
        self.assertEqual(
            str(inspect.signature(Decimal.remainder_near)), "(self, /, other, context=None)"
        )
        kinds = [p.kind for p in inspect.signature(Context.next_toward).parameters.values()]
        self.assertEqual(kinds, [inspect.Parameter.POSITIONAL_ONLY] * 3)
        self.assertEqual(
            list(inspect.signature(Context).parameters),
            ["prec", "rounding", "Emin", "Emax", "capitals", "clamp", "flags", "traps"],
        )


class Digests(unittest.TestCase):
    def test_methods_against_reference_results(self):
        rnd = Lcg(987654321)

        def value():
            kind = rnd() % 12
            if kind == 0:
                return D(int(rnd() % 41) - 20)
            if kind == 1:
                n = 1 + rnd() % 12
                return D("".join("01"[rnd() % 2] for _ in range(n)))
            digits = 1 + rnd() % (6 if kind < 6 else 30 if kind < 10 else 60)
            coef = rnd() % (10**digits)
            exp = int(rnd() % 41) - 20
            if rnd() % 12 == 0:
                exp = int(rnd() % 2001) - 1000
            sign = rnd() % 5 == 0
            return D((int(sign), tuple(int(ch) for ch in str(coef)), exp))

        out = []
        for _ in range(600):
            prec = [1, 2, 5, 9, 16, 28, 28, 28, 40, 60][rnd() % 10]
            c = Context(
                prec=prec,
                rounding=ROUNDINGS[rnd() % 8],
                Emin=-[999999, 50, 10][rnd() % 3],
                Emax=[999999, 50, 10][rnd() % 3],
                clamp=rnd() % 4 == 0,
                traps=[],
            )
            x, y = value(), value()
            small = int(rnd() % (2 * prec + 3)) - prec - 1
            for name in BINARY:
                for other in (y, small) if name in ("scaleb", "rotate", "shift") else (y,):
                    for form in (0, 1):
                        c.clear_flags()
                        if form == 0:
                            r = attempt(lambda: getattr(x, name)(other, context=c))
                        else:
                            r = attempt(lambda: getattr(c, name)(x, other))
                        out.append("%s%d %s %s %s -> %s %s" % (name, form, prec, x, other, r, flags(c)))
            for name in UNARY:
                for form in (0, 1):
                    c.clear_flags()
                    if form == 0:
                        r = attempt(lambda: getattr(x, name)(context=c))
                    else:
                        r = attempt(lambda: getattr(c, name)(x))
                    out.append("%s%d %s %s -> %s %s" % (name, form, prec, x, r, flags(c)))
            t = (int(rnd() % 2), tuple(int(rnd() % 10) for _ in range(rnd() % 8)), int(rnd() % 21) - 10)
            out.append(
                repr(D(t)) + repr(D(list(t))) + repr(D((t[0], list(t[1]), t[2]))) + repr(x.radix()) + repr(c.radix())
            )
        digest = hashlib.sha256("\n".join(out).encode()).hexdigest()
        self.assertEqual(len(out), 24600)
        self.assertEqual(digest, "16e55c61910c7005476f6130660939bb4d59bcb07e158e902932af6d81e020db")

    def test_transcendentals_against_reference_results(self):
        rnd = Lcg(424242)

        def value():
            kind = rnd() % 14
            if kind == 0:
                return D(int(rnd() % 30))
            if kind == 1:
                return D(10) ** (int(rnd() % 21) - 10)
            if kind == 2:
                return D(1) + D(int(rnd() % 1000) - 500).scaleb(-int(rnd() % 30) - 3)
            digits = 1 + rnd() % (5 if kind < 8 else 25 if kind < 12 else 50)
            coef = rnd() % (10**digits)
            exp = int(rnd() % 31) - 20
            if rnd() % 10 == 0:
                exp = int(rnd() % 801) - 400
            if rnd() % 25 == 0:
                exp = int(rnd() % 2000001) - 1000000
            sign = rnd() % 4 == 0
            return D((int(sign), tuple(int(ch) for ch in str(coef)), exp))

        out = []
        for _ in range(300):
            prec = [1, 2, 3, 7, 9, 16, 28, 28, 28, 34, 50, 90][rnd() % 12]
            if rnd() % 200 == 0:
                prec = 250
            c = Context(
                prec=prec,
                rounding=decimal.ROUND_HALF_EVEN if rnd() % 3 else decimal.ROUND_DOWN,
                Emin=-[999999, 60, 12][rnd() % 3],
                Emax=[999999, 60, 12][rnd() % 3],
                clamp=rnd() % 5 == 0,
                traps=[],
            )
            x = value()
            for name in ("exp", "ln", "log10"):
                for form in (0, 1):
                    c.clear_flags()
                    if form == 0:
                        r = attempt(lambda: getattr(x, name)(c))
                    else:
                        r = attempt(lambda: getattr(c, name)(x))
                    out.append("%s%d %s %s -> %s %s" % (name, form, prec, x, r, flags(c)))
        digest = hashlib.sha256("\n".join(out).encode()).hexdigest()
        self.assertEqual(len(out), 1800)
        self.assertEqual(digest, "a651f52744aab58a4487ab24f0b2762ca376f3cb7f98b71cc76c391ba076fa0d")


class HotLoops(unittest.TestCase):
    def test_numeric_builtins(self):
        x, y = D("3.14159"), D("2.5")
        gap = datetime.timedelta(hours=-5)
        total = D(0)
        days = 0
        for i in range(N):
            total += abs(-x) + round(x, i % 4) + round(y) + divmod(x, y)[1] - +y
            days += abs(gap).seconds + (-gap).seconds + divmod(gap, datetime.timedelta(hours=2))[0]
        expected = sum(
            (abs(-x) + round(x, i % 4) + 2 + D("0.64159") - y for i in range(N)), D(0)
        )
        self.assertEqual(total, expected)
        self.assertEqual(days, N * (18000 + 18000 - 3))

    def test_methods_in_loops(self):
        c = Context(prec=12, traps=[])
        x = D("1.5")
        acc = D(0)
        for i in range(N):
            x = x.next_plus(c) if i % 2 else x.next_minus(c)
            acc += x.scaleb(1, c).remainder_near(D(7), c) + x.logb(c) + x.max_mag(-x, c)
            acc += D(i % 9 + 1).ln(c).exp(c).log10(c)
        self.assertEqual(x, D("1.5"))
        reference = Context(prec=12, traps=[])
        want = D(0)
        z = D("1.5")
        for i in range(N):
            z = reference.next_plus(z) if i % 2 else reference.next_minus(z)
            want += reference.remainder_near(reference.scaleb(z, 1), 7) + reference.logb(z) + reference.max_mag(z, -z)
            want += reference.log10(reference.exp(reference.ln(i % 9 + 1)))
        self.assertEqual(acc, want)


if __name__ == "__main__":
    unittest.main()
