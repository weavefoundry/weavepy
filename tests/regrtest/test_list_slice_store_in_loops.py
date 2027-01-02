"""List slice assignment in loops long enough to warm compiled code.

Plain and extended slices, negative steps, values that are lists or
tuples of numbers, aliasing, size mismatches and bad bounds, and
displaced items whose release runs __del__, each against the result
CPython gives.
"""

import gc
import unittest

N = 600


class SliceStores(unittest.TestCase):
    def test_contiguous(self):
        for i in range(N):
            xs = list(range(8))
            xs[2:5] = [0, 0]
            self.assertEqual(xs, [0, 1, 0, 0, 5, 6, 7])
            xs[1:1] = (9, 9, 9)
            self.assertEqual(xs, [0, 9, 9, 9, 1, 0, 0, 5, 6, 7])
            xs[-2:] = [i]
            self.assertEqual(xs[-1], i)
            xs[100:] = [1.5]
            self.assertEqual(xs[-1], 1.5)
            xs[:] = [None, True]
            self.assertEqual(xs, [None, True])

    def test_extended(self):
        for _ in range(N):
            flags = [True] * 20
            for p in (2, 3):
                flags[p * p::p] = [False] * len(range(p * p, 20, p))
            self.assertEqual([i for i, f in enumerate(flags) if f][2:], [2, 3, 5, 7, 11, 13, 17, 19])
            xs = list(range(10))
            xs[::-3] = (0, 0, 0, 0)
            self.assertEqual(xs, [0, 1, 2, 0, 4, 5, 0, 7, 8, 0])
            xs[8:2:-2] = [-1, -2, -3]
            self.assertEqual(xs, [0, 1, 2, 0, -3, 5, -2, 7, -1, 0])
            xs[::2] = xs[1::2]
            self.assertEqual(xs, [1, 1, 0, 0, 5, 5, 7, 7, 0, 0])
            xs[50::3] = []
            self.assertEqual(len(xs), 10)

    def test_aliasing(self):
        for _ in range(N):
            xs = [1, 2, 3]
            xs[:] = xs
            self.assertEqual(xs, [1, 2, 3])
            xs[1:] = xs
            self.assertEqual(xs, [1, 1, 2, 3])
            xs[::2] = xs[:2]
            self.assertEqual(xs, [1, 1, 1, 3])

    def test_errors(self):
        xs = list(range(6))
        for _ in range(N):
            with self.assertRaises(ValueError):
                xs[::2] = [0, 0]
            with self.assertRaises(ValueError):
                xs[::0] = []
            with self.assertRaises(TypeError):
                xs["a":] = [1]
            with self.assertRaises(TypeError):
                xs[1:2] = 5
        self.assertEqual(xs, list(range(6)))

    def test_objects_and_del(self):
        log = []

        class D:
            def __init__(self, n):
                self.n = n

            def __del__(self):
                log.append(self.n)

        for i in range(N):
            xs = [D(1), D(2), 3]
            xs[:2] = [0, 0]
            self.assertEqual(xs, [0, 0, 3])
            ys = [D(5), 6, D(7)]
            ys[::2] = (8, 9)
            self.assertEqual(ys, [8, 6, 9])
            zs = [1, 2]
            zs[:1] = [D(4)]
            self.assertEqual(zs[0].n, 4)
            del zs
            if i == 0:
                gc.collect()
                self.assertEqual(sorted(log), [1, 2, 4, 5, 7])
        gc.collect()
        self.assertEqual(len(log), 5 * N)

    def test_strings_and_containers(self):
        for _ in range(N):
            xs = [1, 2, 3]
            xs[1:2] = "ab"
            self.assertEqual(xs, [1, "a", "b", 3])
            xs[::2] = [(1,), [2]]
            self.assertEqual(xs, [(1,), "a", [2], 3])
            xs[1:3] = iter([7, 8])
            self.assertEqual(xs, [(1,), 7, 8, 3])


if __name__ == "__main__":
    unittest.main()
