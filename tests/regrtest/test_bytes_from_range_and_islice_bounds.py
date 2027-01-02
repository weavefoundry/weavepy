"""`bytes(range(...))`, `bytearray(range(...))`, and lists of bounded
`islice` objects.

A range of byte values converts in place; any value outside
`range(256)` must raise the same ValueError CPython raises. An `islice`
with a far bound over a short source must stop at the source's end.
"""

import itertools
import unittest


class BytesFromRange(unittest.TestCase):
    def test_values(self):
        for _ in range(2000):
            self.assertEqual(bytes(range(10)), bytes([0, 1, 2, 3, 4, 5, 6, 7, 8, 9]))
            self.assertEqual(bytes(range(256))[-1], 255)
            self.assertEqual(bytes(range(10, 0, -3)), b"\n\x07\x04\x01")
            self.assertEqual(bytes(range(0, 300, 100)), b"\x00d\xc8")
            self.assertEqual(bytes(range(5, 5)), b"")
            self.assertEqual(bytearray(range(3)), bytearray(b"\x00\x01\x02"))

    def test_out_of_range(self):
        for r in (range(257), range(-1, 3), range(3, -2, -1),
                  range(0, 400, 100), range(10**20, 10**20 + 1),
                  range(2**63 - 2, 2**63 + 2)):
            with self.assertRaises(ValueError):
                bytes(r)
            with self.assertRaises(ValueError):
                bytearray(r)


class IsliceBounds(unittest.TestCase):
    def test_lists(self):
        L = list(range(20))
        for _ in range(2000):
            self.assertEqual(list(itertools.islice(itertools.count(), 5)), [0, 1, 2, 3, 4])
            self.assertEqual(list(itertools.islice(range(3), 10**9)), [0, 1, 2])
            self.assertEqual(list(itertools.islice(L, 2, 100, 7)), [2, 9, 16])
            self.assertEqual(list(itertools.islice(itertools.count(), 3, 3)), [])
            self.assertEqual(list(itertools.islice(itertools.cycle("ab"), 1, 6, 2)),
                             ["b", "b", "b"])


if __name__ == "__main__":
    unittest.main()
