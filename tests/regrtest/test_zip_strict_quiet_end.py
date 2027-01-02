"""The end of `zip(..., strict=True)` over plain sequences: equal lengths
end the loop with every source exhausted (a list grown afterwards still
yields nothing through its old iterator), and unequal ones raise
`ValueError` naming the longer or shorter argument, from loops, an
`enumerate` over the zip, and `list()`, in loops long enough for every
tier."""

import unittest

N = 3000


class ZipStrictQuietEnd(unittest.TestCase):
    def test_equal_lengths(self):
        a, b, c = [1, 2, 3], (4, 5, 6), "xyz"
        total = 0
        for _ in range(N):
            for x, y in zip(a, b, strict=True):
                total += x + y
            for x, y, z in zip(a, b, c, strict=True):
                total += x
        self.assertEqual(total, N * (21 + 6))

    def test_sources_exhausted(self):
        for _ in range(N):
            a = [1, 2]
            b = [3, 4]
            ia, ib = iter(a), iter(b)
            for _ in zip(ia, ib, strict=True):
                pass
            a.append(9)
            b.append(9)
            self.assertEqual(list(ia), [])
            self.assertEqual(list(ib), [])

    def test_second_longer(self):
        a, b = [1, 2], [1, 2, 3]
        for _ in range(N):
            with self.assertRaisesRegex(ValueError, "argument 2 is longer"):
                for _ in zip(a, b, strict=True):
                    pass

    def test_second_shorter(self):
        a, b = [1, 2, 3], [1, 2]
        for _ in range(N):
            with self.assertRaisesRegex(ValueError, "argument 2 is shorter"):
                for _ in zip(a, b, strict=True):
                    pass

    def test_third_longer(self):
        a, b, c = [1], [1], [1, 2]
        for _ in range(N):
            with self.assertRaisesRegex(ValueError, "argument 3 is longer"):
                for _ in zip(a, b, c, strict=True):
                    pass

    def test_enumerate_and_list(self):
        a, b = range(4), [5, 6, 7, 8]
        for _ in range(N):
            n = 0
            for i, (x, y) in enumerate(zip(a, b, strict=True)):
                n += i
            self.assertEqual(n, 6)
            self.assertEqual(len(list(zip(a, b, strict=True))), 4)

    def test_empty(self):
        for _ in range(N):
            for _ in zip([], (), strict=True):
                self.fail()
            self.assertEqual(list(zip(strict=True)), [])

    def test_next_after_end(self):
        for _ in range(N):
            z = zip([1], [2], strict=True)
            for _ in z:
                pass
            with self.assertRaises(StopIteration):
                next(z)


if __name__ == "__main__":
    unittest.main()
