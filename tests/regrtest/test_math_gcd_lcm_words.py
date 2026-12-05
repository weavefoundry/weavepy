"""`math.gcd` and `math.lcm` of machine-word arguments, in hot loops.

Word arguments take a word-sized path; results past 63 bits, big
arguments, bools, zeros, negatives, and bad types must answer as the
general path does.
"""

import math
import unittest


def ref_gcd(*xs):
    g = 0
    for x in xs:
        a, b = abs(g), abs(x)
        while b:
            a, b = b, a % b
        g = a
    return g


def ref_lcm(*xs):
    if not xs:
        return 1
    acc = abs(xs[0])
    for x in xs[1:]:
        if acc == 0 or x == 0:
            acc = 0
        else:
            acc = acc * abs(x) // ref_gcd(acc, x)
    return acc


class GcdLcmWords(unittest.TestCase):
    def test_loops(self):
        for i in range(-3000, 3000):
            self.assertEqual(math.gcd(i, 360), ref_gcd(i, 360))
            self.assertEqual(math.lcm(i, 6), ref_lcm(i, 6))
            self.assertEqual(math.lcm(4, 6, i), ref_lcm(4, 6, i))

    def test_edges(self):
        big = 2**63
        cases = [
            (),
            (0,),
            (-7,),
            (0, 0),
            (True, 4),
            (False, 4),
            (-(2**63), 0),
            (-(2**63), -(2**63)),
            (2**62, 3),
            (2**40, 2**40 + 1),
            (big, 6),
            (big * 3, 2**70),
            (12, 18, 30),
            (7, 0, 5),
        ]
        for args in cases:
            with self.subTest(args=args):
                self.assertEqual(math.gcd(*args), ref_gcd(*args))
                self.assertEqual(math.lcm(*args), ref_lcm(*args))
                self.assertIs(type(math.gcd(*args)), int)
                self.assertIs(type(math.lcm(*args)), int)

    def test_lcm_past_a_word(self):
        self.assertEqual(math.lcm(2**40, 3**20), 2**40 * 3**20)
        self.assertEqual(math.lcm(2**62, 3), 3 * 2**62)
        self.assertEqual(math.lcm(-(2**63), 1), 2**63)

    def test_bad_types(self):
        for _ in range(200):
            with self.assertRaises(TypeError):
                math.gcd(4, 2.0)
            with self.assertRaises(TypeError):
                math.lcm(4, "2")
            with self.assertRaises(TypeError):
                math.lcm(0, 2.5)


if __name__ == "__main__":
    unittest.main()
