"""Slices whose steps are as large as an index goes, and larger."""

import array
import sys
import unittest

ENDS = (0, None, 1, 2, -1, -2, 100, -100, sys.maxsize, -sys.maxsize - 1,
        2 ** 70, -2 ** 70)
STEPS = (1, -1, 3, -3, sys.maxsize, -sys.maxsize, -sys.maxsize - 1, 2 ** 70,
         -2 ** 70)


class HugeSteps(unittest.TestCase):
    def test_reads(self):
        for make in (list, tuple, bytes, bytearray, range, str,
                     lambda v: array.array("i", v),
                     lambda v: memoryview(bytes(v))):
            for size in (0, 1, 5):
                seq = make(range(size)) if make not in (range, str) else (
                    range(size) if make is range else "abcde"[:size])
                for start in ENDS:
                    for stop in ENDS:
                        for step in STEPS:
                            key = slice(start, stop, step)
                            want = [seq[i] for i in
                                    range(*key.indices(size))]
                            self.assertEqual(list(seq[key]), want,
                                             (type(seq), key))

    def test_stores_and_deletions(self):
        for start in ENDS:
            for stop in ENDS:
                for step in STEPS[2:]:
                    key = slice(start, stop, step)
                    at = list(range(*key.indices(5)))
                    want = list(range(5))
                    for i in at:
                        want[i] = 9
                    for make in (list, bytearray,
                                 lambda v: array.array("i", v)):
                        seq = make(range(5))
                        seq[key] = make([9] * len(at))
                        self.assertEqual(list(seq), want, key)
                        seq = make(range(5))
                        del seq[key]
                        self.assertEqual(
                            list(seq),
                            [i for i in range(5) if i not in at], key)


if __name__ == "__main__":
    unittest.main()
