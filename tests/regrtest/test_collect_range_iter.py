"""`list()`, `tuple()` and `sorted()` of a range's iterator
(`reversed(range(n))`, `iter(range(...))` partly consumed): the ints at
once, in order, negative and large steps, an empty rest, values near the
64-bit limits, and the iterator left exhausted as stepping it leaves it."""

import sys
import unittest


class CollectRangeIter(unittest.TestCase):
    def test_values(self):
        for i in range(2000):
            r = (list(reversed(range(20))), tuple(iter(range(3, 30, 7))), list(reversed(range(10, -10, -3))),
                 sorted(reversed(range(5))), list(iter(range(0))))
        self.assertEqual(r[0], list(range(19, -1, -1)))
        self.assertEqual(r[1], (3, 10, 17, 24))
        self.assertEqual(r[2], [-8, -5, -2, 1, 4, 7, 10])
        self.assertEqual(r[3], [0, 1, 2, 3, 4])
        self.assertEqual(r[4], [])

    def test_partial_and_exhausted(self):
        it = iter(range(10))
        next(it)
        next(it)
        self.assertEqual(list(it), list(range(2, 10)))
        self.assertEqual(list(it), [])
        with self.assertRaises(StopIteration):
            next(it)
        big = sys.maxsize
        self.assertEqual(list(iter(range(big - 3, big))), [big - 3, big - 2, big - 1])
        self.assertEqual(list(reversed(range(-big - 1, -big + 2))), [-big + 1, -big, -big - 1])


if __name__ == "__main__":
    unittest.main()
