"""`+`, `-`, `*`, `//` and `%` of ints within 128 bits, done in 128-bit
arithmetic, agree with the same operations on the operands shifted past
128 bits (which take the general bignum path): signs, floor rounding, the
64- and 128-bit edges, results that fit a machine int again, and zero
divisors."""

import random
import unittest

EDGES = [0, 1, -1, 2, -2, 3, -3, 12345, -12345, 2**63 - 1, -2**63, 2**63, -2**63 - 1,
         2**64, -2**64, 2**126, -2**126, 2**127 - 1, -2**127, 2**127, -2**127 - 1, 2**128]
S = 200


def values():
    r = random.Random(7)
    out = list(EDGES)
    for _ in range(150):
        v = r.getrandbits(r.choice((8, 40, 62, 63, 64, 65, 100, 126, 127, 128)))
        out.append(-v if r.random() < 0.5 else v)
    return out


class WideIntArithmeticTests(unittest.TestCase):
    def test_against_shifted(self):
        vals = values()
        for x in vals:
            for y in vals[:50]:
                X, Y = x << S, y << S
                self.assertEqual(x + y, (X + Y) >> S)
                self.assertEqual(x - y, (X - Y) >> S)
                self.assertEqual(x * y, (X * y) >> S)
                if y == 0:
                    with self.assertRaises(ZeroDivisionError):
                        x // y
                    with self.assertRaises(ZeroDivisionError):
                        x % y
                    continue
                q, m = x // y, x % y
                self.assertEqual(q, X // Y)
                self.assertEqual(m, (X % Y) >> S)
                self.assertEqual(q * y + m, x)
                self.assertTrue(0 <= m < y if y > 0 else y < m <= 0)

    def test_results_and_types(self):
        n = 987654321
        for _ in range(2000):
            self.assertEqual((n * n * n) // 12345, 78041176888902033949657)
            self.assertEqual((n * n * n) % 12345, 2496)
            self.assertIs(type((n * n * n) // (n * n)), int)
            self.assertEqual((n * n * n) // (n * n), n)
            self.assertEqual((2**64 + 5) - 2**64, 5)
            self.assertEqual(-(2**127) // -1, 2**127)
            self.assertEqual(-(2**127) % -1, 0)
            self.assertEqual((2**127 - 1) + 1, 2**127)
            self.assertEqual(True + (2**64), 2**64 + 1)


if __name__ == "__main__":
    unittest.main()
