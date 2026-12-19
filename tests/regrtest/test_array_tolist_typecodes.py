"""array.tolist(), list(a) and tuple(a) for every typecode, in hot code:
values at each type's limits, empty arrays, and the item types."""

import array
import sys
import unittest
import warnings

LIMITS = {
    "b": [-128, 0, 127],
    "B": [0, 1, 255],
    "h": [-32768, -1, 32767],
    "H": [0, 65535],
    "i": [-(2**31), -5, 2**31 - 1],
    "I": [0, 2**32 - 1],
    "l": [-(2**31), 7, 2**31 - 1],
    "L": [0, 2**32 - 1],
    "q": [-(2**63), -1, 2**63 - 1],
    "Q": [0, 2**63, 2**64 - 1],
    "f": [0.5, -2.25, 1e10],
    "d": [0.1, -1e300, float("inf")],
}


class ArrayToListTest(unittest.TestCase):
    def test_each_typecode(self):
        for _ in range(500):
            for tc, values in LIMITS.items():
                a = array.array(tc, values)
                want = [float(v) if tc in "fd" else v for v in values]
                self.assertEqual(a.tolist(), want)
                self.assertEqual(list(a), want)
                self.assertEqual(tuple(a), tuple(want))
                kind = float if tc in "fd" else int
                self.assertTrue(all(type(v) is kind for v in a.tolist()))

    def test_empty_and_long(self):
        for _ in range(500):
            self.assertEqual(array.array("i").tolist(), [])
            self.assertEqual(list(array.array("d")), [])
            big = array.array("q", range(1000))
            self.assertEqual(big.tolist(), list(range(1000)))

    def test_float_precision(self):
        for _ in range(500):
            self.assertEqual(array.array("f", [0.1]).tolist(), [0.10000000149011612])

    def test_unicode_typecode(self):
        with warnings.catch_warnings():
            warnings.simplefilter("ignore", DeprecationWarning)
            a = array.array("u", "hey")
        for _ in range(500):
            self.assertEqual(a.tolist(), ["h", "e", "y"])

    def test_mutation_between_reads(self):
        a = array.array("i", [1, 2])
        for i in range(500):
            a.append(i)
            self.assertEqual(a.tolist()[-1], i)
            self.assertEqual(len(a.tolist()), i + 3)


if __name__ == "__main__":
    unittest.main()
