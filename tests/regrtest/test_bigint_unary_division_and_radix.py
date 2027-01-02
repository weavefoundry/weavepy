"""Big ints through unary operators in compiled loops, abs(), floor
division and modulo by a machine int, hex(), oct() and bin(), and str()
and repr(), checked against values built independently of each path."""

import random
import sys
import unittest

BIG = 3**400 + 5


def neg_loop(x, n):
    out = None
    for _ in range(n):
        out = -x
    return out


def pos_loop(x, n):
    out = None
    for _ in range(n):
        out = +x
    return out


def inv_loop(x, n):
    out = None
    for _ in range(n):
        out = ~x
    return out


def mixed_neg(values):
    return [-v for v in values]


class UnaryTests(unittest.TestCase):
    def test_compiled_unary(self):
        for x in (BIG, -BIG, 2**63, -(2**63), 2**64):
            for _ in range(3):
                self.assertEqual(neg_loop(x, 300), 0 - x)
                self.assertEqual(inv_loop(x, 300), -x - 1)
                self.assertIs(pos_loop(x, 300), x)

    def test_mixed_site(self):
        values = [1, BIG, -7, 2.5, -BIG, True, 2**63, complex(1, -2), -(2**63)]
        for _ in range(200):
            got = mixed_neg(values)
        self.assertEqual(got, [0 - v for v in values])
        self.assertEqual(type(got[5]), int)
        self.assertEqual(got[8], 2**63)

    def test_errors_in_a_loop(self):
        def inv_all(values):
            return [~v for v in values]

        for _ in range(200):
            self.assertEqual(inv_all([BIG, 5]), [-BIG - 1, -6])
        with self.assertRaises(TypeError):
            inv_all([BIG, 2.5])
        with self.assertRaises(TypeError):
            inv_all([BIG, complex(1, 1)])

    def test_abs(self):
        m = -BIG
        for _ in range(300):
            r = abs(m)
        self.assertEqual(r, BIG)
        self.assertIs(abs(BIG), BIG)
        self.assertEqual(abs(-(2**63)), 2**63)


class DivisionTests(unittest.TestCase):
    def test_floor_division_and_modulo(self):
        rng = random.Random(5)
        values = [BIG, -BIG, 2**64, -(2**64), 2**64 - 1, 2**128 + 1, 10**40, -(10**40) + 3]
        values += [rng.getrandbits(rng.randrange(65, 700)) * rng.choice((1, -1))
                   for _ in range(100)]
        divisors = [1, -1, 2, -2, 7, -7, 10, 1000007, -1000007, 10**9 + 7,
                    2**31, 2**32 - 1, -(2**32 - 1), 2**32, -(2**32), 2**40 + 3]
        for x in values:
            for d in divisors:
                q, r = x // d, x % d
                self.assertEqual(q * d + r, x)
                if d > 0:
                    self.assertTrue(0 <= r < d)
                else:
                    self.assertTrue(d < r <= 0)
                self.assertEqual((q, r), divmod(x, d))

    def test_zero_divisor(self):
        with self.assertRaises(ZeroDivisionError):
            BIG % 0
        with self.assertRaises(ZeroDivisionError):
            BIG // 0


class RadixTests(unittest.TestCase):
    def test_round_trips(self):
        rng = random.Random(9)
        values = [2**63, 2**64 - 1, 2**64, 2**64 + 1, 2**127, 2**128 - 1, 2**128,
                  BIG, 8**30, 2**192 - 1]
        values += [rng.getrandbits(rng.randrange(64, 1200)) for _ in range(100)]
        values += [-v for v in list(values)]
        for v in values:
            for f, base, prefix in ((hex, 16, "0x"), (oct, 8, "0o"), (bin, 2, "0b")):
                s = f(v)
                self.assertEqual(int(s, base), v)
                self.assertTrue(s.lstrip("-").startswith(prefix))
                digits = s.lstrip("-")[2:]
                self.assertNotEqual(digits[0], "0")
                self.assertEqual(s, ("-" if v < 0 else "") + prefix + format(abs(v), prefix[1]))

    def test_known_values(self):
        self.assertEqual(hex(2**64), "0x10000000000000000")
        self.assertEqual(hex(-(2**64)), "-0x10000000000000000")
        self.assertEqual(oct(2**64), "0o2000000000000000000000")
        self.assertEqual(bin(2**64 + 1), "0b1" + "0" * 63 + "1")
        self.assertEqual(hex(2**68 - 1), "0x" + "f" * 17)


class DecimalTextTests(unittest.TestCase):
    def test_str_and_repr(self):
        rng = random.Random(3)
        values = [10**18, 10**19, 10**19 - 1, 2**64, 2**128, 10**38, 10**39 - 1,
                  10**200, BIG, 10**9 * (2**70)]
        values += [rng.getrandbits(rng.randrange(129, 3000)) for _ in range(100)]
        values += [-v for v in list(values)]
        for v in values:
            s = str(v)
            self.assertEqual(int(s), v)
            self.assertEqual(repr(v), s)
            self.assertEqual(f"{v}", s)
            self.assertTrue(s.isascii())
        self.assertEqual(str(10**200), "1" + "0" * 200)
        self.assertEqual(str(-(10**40) - 9), "-1" + "0" * 39 + "9")

    def test_digit_limit(self):
        old = sys.get_int_max_str_digits()
        try:
            sys.set_int_max_str_digits(1000)
            with self.assertRaises(ValueError):
                str(10**2000)
            with self.assertRaises(ValueError):
                repr(10**2000)
        finally:
            sys.set_int_max_str_digits(old)


if __name__ == "__main__":
    unittest.main()
