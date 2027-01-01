"""Ints of a few machine words: the sums, products, shifts, quotients, and
texts of values around the edges of the words, against the same results
worked out from digits that fit in one.
"""

import sys
import unittest
from fractions import Fraction

WORD = 1 << 32


def digits(n):
    """The magnitude's 32-bit digits, the least significant first."""
    out = []
    n = abs(n)
    while n:
        out.append(n % WORD)
        n //= WORD
    return out


def number(ds):
    """The int of the digits, through its bytes."""
    data = b"".join(int(d).to_bytes(4, "little") for d in ds)
    return int.from_bytes(data, "little")


def add(xs, ys):
    out, carry = [], 0
    for i in range(max(len(xs), len(ys)) + 1):
        total = carry
        total += xs[i] if i < len(xs) else 0
        total += ys[i] if i < len(ys) else 0
        out.append(total % WORD)
        carry = total // WORD
    return out


def multiply(xs, ys):
    out = [0] * (len(xs) + len(ys) + 1)
    for i, x in enumerate(xs):
        carry = 0
        for j, y in enumerate(ys):
            # (In halves, so that each product fits in a word.)
            low = x * (y & 0xFFFF)
            high = x * (y >> 16)
            total = out[i + j] + carry + low + ((high & 0xFFFF) << 16)
            out[i + j] = total % WORD
            carry = total // WORD + (high >> 16)
        out[i + len(ys)] += carry
    return out


def decimal(n):
    """The digits of `str(abs(n))`, nine at a time."""
    parts = []
    ds = digits(n)
    while any(ds):
        rest = 0
        for i in reversed(range(len(ds))):
            whole = rest * WORD + ds[i]
            ds[i], rest = whole // 10**9, whole % 10**9
        parts.append(rest)
    if not parts:
        return "0"
    return "".join([str(parts[-1])] + ["%09d" % p for p in parts[-2::-1]])


def values():
    out = [0, 1, 7, 10**18, 10**19, 10**38, 10**39]
    for bits in (31, 32, 62, 63, 64, 65, 95, 96, 127, 128, 129, 192, 256,
                 511, 512, 513, 1023, 1024, 1025, 2047, 2048, 2049, 2200):
        p = 1 << bits
        out += [p - 1, p, p + 1, p // 3, p // 7 * 5]
    return out


VALUES = values()
SIGNED = VALUES + [-v for v in VALUES if v]


def settled(f, *args):
    """`f` of the arguments, asked until its code is compiled."""
    first = f(*args)
    for _ in range(300):
        again = f(*args)
        if again != first or type(again) is not type(first):
            raise AssertionError((args, first, again))
    return first


class IntsPastAWord(unittest.TestCase):
    def test_sums_and_differences(self):
        few = VALUES[::3]
        for a in VALUES:
            da = digits(a)
            self.assertEqual(number(da), a)
            for b in few:
                total = number(add(da, digits(b)))
                self.assertEqual(a + b, total)
                self.assertEqual(-a - b, -total)
                self.assertEqual(-a + -b, -total)
                self.assertEqual(total - b, a)
                self.assertEqual(total - a, b)
                self.assertEqual(b - total, -a)
                self.assertEqual(-total + b, -a)
                self.assertEqual(total + -total, 0)

    def test_products(self):
        few = VALUES[1::4]
        for a in VALUES[1:]:
            da = digits(a)
            for b in few:
                want = number(multiply(da, digits(b)))
                self.assertEqual(a * b, want)
                self.assertEqual(-a * b, -want)
                self.assertEqual(a * -b, -want)
                self.assertEqual(-a * -b, want)
                self.assertEqual(want // b, a)
                self.assertEqual(want % b, 0)
            self.assertEqual(a * 0, 0)
            self.assertEqual(0 * -a, 0)

    def test_shifts(self):
        for a in SIGNED:
            for by in (0, 1, 31, 32, 63, 64, 65, 127, 128, 200, 1000, 2100):
                power = number([0] * (by // 32) + [1 << by % 32])
                self.assertEqual(a << by, a * power)
                # (Rounded down, whatever the sign.)
                low = a >> by
                self.assertTrue(0 <= a - low * power < power, (a, by))
        with self.assertRaises(ValueError):
            VALUES[-1] << -1
        with self.assertRaises(ValueError):
            VALUES[-1] >> -1
        self.assertEqual(-1 >> 5000, -1)
        self.assertEqual(-(1 << 70) >> 5000, -1)
        self.assertEqual((1 << 70) >> 5000, 0)

    def test_loops_that_keep_a_temporary(self):
        # The results take the place of operands nothing else holds, and
        # never of one that something does.
        def work(a, b, c):
            kept = []
            x = a
            for i in range(60):
                y = x
                x = (x + b) * 3 - c
                x = (x ^ 0) + (b << (i % 5))
                kept.append(y)
                if i % 20 == 19:
                    x = x >> 90
            return x, kept

        a, b, c = (1 << 200) // 3, (1 << 130) + 5, -(1 << 66)
        x, want = a, []
        for i in range(60):
            want.append(digits(x))
            plus = number(add(digits(x), digits(b)))
            x = plus + plus + plus + (1 << 66)
            x = x + b * 2 ** (i % 5)
            if i % 20 == 19:
                x = x // 2**90
        for _ in range(40):
            got, kept = work(a, b, c)
            self.assertEqual(got, x)
            self.assertEqual([digits(k) for k in kept], want)
        self.assertEqual((a, b, c),
                         ((1 << 200) // 3, (1 << 130) + 5, -(1 << 66)))

    def test_results_that_fit_a_word(self):
        def minus(a, b):
            return a - b

        big = (1 << 300) + 12345
        for small in (0, 1, -1, 2**63 - 1, -(2**63), 2**62):
            other = big - small
            self.assertEqual(settled(minus, big, other), small)
            # (Small ones are interned, and index, as others.)
            self.assertEqual(hash(big - other), hash(small))
        self.assertIs([1, 2][big - (big - 1)], 2)
        self.assertEqual(type(big - big), int)

    def test_bools_and_subclasses(self):
        class Count(int):
            pass

        big = (1 << 150) + 1
        self.assertEqual(settled(lambda: big + True), big + 1)
        self.assertEqual(settled(lambda: False - big), -big)
        self.assertEqual(settled(lambda: Count(big) + Count(big)), big * 2)
        self.assertIs(type(Count(big) + 1), int)

    def test_decimal_text(self):
        def percent(v):
            return "%d|%s|%i" % (v, v, v)

        def spec(v):
            return f"{v}|{v:d}|{v:,}|{v:+}"

        def wide(v):
            return "%700d|%-700d|%+d|%.650d|% d" % (v, v, v, v, v)

        for v in SIGNED:
            if abs(v) >= 1 << 2049:
                continue
            text = decimal(v)
            sign = "-" if v < 0 else ""
            signed = sign + text
            self.assertEqual(str(v), signed)
            self.assertEqual(repr(v), signed)
            self.assertEqual(percent(v), "|".join([signed] * 3))
            grouped = text[::-1]
            grouped = ",".join(grouped[i:i + 3]
                               for i in range(0, len(grouped), 3))[::-1]
            self.assertEqual(spec(v), "|".join(
                [signed, signed, sign + grouped, (sign or "+") + text]))
            self.assertEqual(wide(v), "|".join(
                [signed.rjust(700), signed.ljust(700), (sign or "+") + text,
                 sign + text.rjust(650, "0"), (sign or " ") + text]))
            self.assertEqual(int(signed), v)
            self.assertEqual(int("  " + signed + "\n"), v)
            self.assertEqual(int("+" + text), abs(v))
            self.assertEqual(int("000" + text), abs(v))
        self.assertEqual(percent(True), "1|True|1")

    def test_texts_past_the_limit(self):
        limit = sys.get_int_max_str_digits()
        self.addCleanup(sys.set_int_max_str_digits, limit)
        sys.set_int_max_str_digits(640)
        fits, past = 10**639, 10**640
        self.assertEqual("%d" % fits, "1" + "0" * 639)
        self.assertEqual(int("1" + "0" * 639), fits)
        for call in (lambda: str(past), lambda: repr(past),
                     lambda: int("1" + "0" * 640)):
            with self.assertRaises(ValueError):
                call()
        # (A base that is a power of two has no limit.)
        self.assertEqual(int("1" + "0" * 2000, 16), 1 << 8000)

    def test_digits_of_a_base(self):
        def read(text, base):
            return int(text, base)

        letters = "0123456789abcdefghijklmnopqrstuvwxyz"
        for v in (0, 5, 2**31, 2**63 - 1, 2**63, 2**64, 2**127 + 9,
                  (1 << 300) // 7):
            for base in (2, 3, 8, 10, 16, 36):
                text, left = "", v
                while left:
                    left, d = divmod(left, base)
                    text = letters[d] + text
                text = text or "0"
                prefix = {2: "0b", 8: "0o", 16: "0x"}.get(base, "")
                for body in {text, text.upper(), prefix + text,
                             prefix.upper() + text}:
                    self.assertEqual(read(body, base), v, (body, base))
                    self.assertEqual(read("-" + body, base), -v)
                    self.assertEqual(read(" +" + body + " ", base), v)
                if prefix:
                    self.assertEqual(read(prefix + text, 0), v)
                    self.assertEqual(read("-" + prefix + text, 0), -v)
                    self.assertEqual(read(prefix + "_" + text, 0), v)
            self.assertEqual(read(str(v), 0), v)
        # (A prefix is digits in a base that has them.)
        self.assertEqual(read("0b1", 16), 0xB1)
        self.assertEqual(read("0x1", 36), 33 * 36 + 1)
        self.assertEqual(read("00", 0), 0)

    def test_texts_that_are_no_number(self):
        def read(text, base):
            return int(text, base)

        for text, base in (
                ("0x", 16), ("0x", 0), ("-0x", 16), ("0x-1", 16),
                ("0x+1", 16), ("0x0x1", 16), ("0b2", 2), ("0b", 2),
                ("0o8", 8), ("010", 0), ("0x1", 8), ("0b1", 8), ("", 16),
                ("-", 16), ("--1", 10), ("- 1", 10), ("1 1", 10),
                ("0x 1", 16), ("g", 16), ("_1", 16), ("1_", 16),
                ("1__1", 16), ("0x__1", 16), ("\x001", 10),
                ("1" * 30 + "x", 10), ("1" * 30 + "-", 10),
                ("+-" + "1" * 30, 10), ("f" * 40 + "g", 16)):
            for _ in range(3):
                with self.assertRaises(ValueError, msg=(text, base)) as c:
                    read(text, base)
                self.assertEqual(
                    str(c.exception),
                    f"invalid literal for int() with base {base}: {text!r}")
        for base in (1, 37, -1, 2**70):
            with self.assertRaises(ValueError):
                read("1", base)
        with self.assertRaises(TypeError):
            read("1", "1")
        with self.assertRaises(TypeError):
            read(5, 10)
        self.assertEqual(read("\u0661\u0662" * 12, 10), int("12" * 12))

    def test_floats(self):
        def to_float(v):
            return float(v)

        for v in SIGNED:
            if abs(v) >= 1 << 1023:
                continue
            got = settled(to_float, v)
            self.assertIs(type(got), float)
            # The nearest float: no neighbor is nearer.
            self.assert_nearest(got, Fraction(v))
        for v in (1 << 1024, -(1 << 1024), 10**400):
            for _ in range(3):
                with self.assertRaises(OverflowError) as caught:
                    to_float(v)
                self.assertEqual(str(caught.exception),
                                 "int too large to convert to float")

    def assert_nearest(self, got, exact):
        import math
        here = abs(Fraction(got) - exact)
        for other in (math.nextafter(got, math.inf),
                      math.nextafter(got, -math.inf)):
            if math.isinf(other):
                continue
            there = abs(Fraction(other) - exact)
            self.assertLessEqual(here, there)
            if here == there:
                # (Half way between: the even one.)
                mantissa = math.frexp(got)[0] * 2**53
                self.assertEqual(mantissa % 2, 0)

    def test_quotients(self):
        def divide(a, b):
            return a / b

        few = [v for v in VALUES[2::5] if v]
        for a in SIGNED[::2]:
            for b in few:
                exact = Fraction(a, b)
                if abs(exact) >= 1 << 1023:
                    continue
                if exact and abs(exact) < Fraction(1, 1 << 1022):
                    continue
                got = divide(a, b)
                self.assert_nearest(got, exact)
                self.assertEqual(divide(a, -b), -got)
        # Half way between two floats, and just past it.
        half = (1 << 53) + 1
        for scale in (1, 1 << 11, 1 << 40, 1 << 80, 1 << 200):
            big = half * scale
            self.assertEqual(divide(big, scale), float(1 << 53))
            if scale > 1:
                self.assertEqual(divide(big + 1, scale),
                                 float((1 << 53) + 2))
        self.assertEqual(divide((1 << 53) - 1 << 80, 1 << 80),
                         float((1 << 53) - 1))
        with self.assertRaises(ZeroDivisionError):
            divide(1 << 100, 0)
        with self.assertRaises(OverflowError) as caught:
            divide(1 << 2000, 3)
        self.assertEqual(str(caught.exception),
                         "integer division result too large for a float")
        self.assertEqual(str(divide(0, -(1 << 100))), "-0.0")

    def test_quotients_below_the_least_normal_float(self):
        tiny = 5e-324
        self.assertEqual(1 / (1 << 1074), tiny)
        self.assertEqual(3 / (1 << 1075), 2 * tiny)
        self.assertEqual(1 / (1 << 1075), 0.0)
        self.assertEqual(((1 << 60) + 1) / (1 << 1135), tiny)
        self.assertEqual(-1 / (1 << 1200), 0.0)
        self.assertEqual(str(-1 / (1 << 1200)), "-0.0")
        for n in ((1 << 70) // 3, (1 << 54) - 1, 12345678901234567891):
            for bits in (1080, 1100, 1120, 1135, 1140):
                exact = Fraction(n, 1 << bits)
                units = exact * (1 << 1074)
                # (Rounded once, half to even, as `round` does.)
                self.assertEqual(n / (1 << bits), round(units) * tiny)


if __name__ == "__main__":
    unittest.main()
