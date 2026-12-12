"""Lanes found by the i95 sweep: extended slice deletion, equal-width
slice stores, and `sum` over a `map` of a builtin."""

import unittest

N = 300


class Noisy:
    log = []

    def __init__(self, v):
        self.v = v

    def __del__(self):
        Noisy.log.append(self.v)


class SliceDeleteTests(unittest.TestCase):
    def test_against_reference(self):
        def ref(xs, sl):
            idx = sorted(set(range(len(xs))[sl]))
            return [x for i, x in enumerate(xs) if i not in idx]

        slices = [slice(None, None, 2), slice(1, None, 3), slice(None, None, -2),
                  slice(-1, 2, -3), slice(5, 1, -1), slice(2, 2, 2),
                  slice(100, None, 2), slice(None, -100, -1), slice(3, 17, 4),
                  slice(-2, None, 5), slice(None, None, -1), slice(0, 20, 1)]
        for n in (0, 1, 2, 7, 20):
            for sl in slices:
                for i in range(20):
                    xs = list(range(n))
                    del xs[sl]
                self.assertEqual(xs, ref(list(range(n)), sl), (n, sl))

    def test_zero_step_and_order(self):
        xs = [1, 2, 3]
        with self.assertRaises(ValueError):
            del xs[::0]
        Noisy.log = []
        ys = [Noisy(i) for i in range(6)]
        del ys[::-2]
        self.assertEqual([y.v for y in ys], [0, 2, 4])
        self.assertEqual(Noisy.log, [1, 3, 5])


class SliceStoreTests(unittest.TestCase):
    def test_equal_and_unequal_widths(self):
        def run(xs, sl, ys):
            out = None
            for i in range(N):
                zs = list(xs)
                zs[sl] = ys
                out = zs
            return out

        base = list(range(8))
        for sl, ys in ((slice(2, 5), [7, 8, 9]), (slice(2, 5), (7, 8)),
                       (slice(2, 5), [7, 8, 9, 10]), (slice(-3, None), "abc"),
                       (slice(None, 2), []), (slice(6, 2), [1]),
                       (slice(None), base), (slice(1, 7, 2), [0, 0, 0])):
            expect = list(base)
            expect[sl] = ys
            self.assertEqual(run(base, sl, ys), expect, (sl, ys))

    def test_fresh_and_shared_values(self):
        held = [1, 2]
        out = None
        for i in range(N):
            xs = [0, 0, 0, 0]
            xs[1:3] = held
            xs[0:1] = [i]
            out = xs
        self.assertEqual(held, [1, 2])
        self.assertEqual(out, [N - 1, 1, 2, 0])
        xs = [1, 2, 3]
        for i in range(50):
            xs[0:3] = xs
        self.assertEqual(xs, [1, 2, 3])

    def test_evicted_released(self):
        Noisy.log = []
        xs = [Noisy(i) for i in range(4)]
        xs[1:3] = [9, 9]
        self.assertEqual(sorted(Noisy.log), [1, 2])


class SumMapTests(unittest.TestCase):
    def test_sum_of_map(self):
        words = "the quick brown fox".split()

        def run(f, xs, start=0):
            out = None
            for i in range(N):
                out = sum(map(f, xs), start)
            return out

        self.assertEqual(run(len, words), 16)
        self.assertEqual(run(len, tuple(words), 10), 26)
        self.assertEqual(run(abs, [-1.5, 2, -3]), 6.5)
        self.assertEqual(run(len, []), 0)
        with self.assertRaises(TypeError):
            run(len, ["ab", 3])
        it = map(len, ["ab", 3, "c"])
        with self.assertRaises(TypeError):
            sum(it)
        self.assertEqual(list(it), [1])


if __name__ == "__main__":
    unittest.main()
