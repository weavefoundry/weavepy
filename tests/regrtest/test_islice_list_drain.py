"""`list(islice(src, ..., stop))` over a source whose steps run no code,
taken in one pass, keeps CPython's items and leaves the adapter and its
source where CPython's `islice` leaves them: done and its source let go at
the stop, skipped items consumed, a source shorter than the stop, steps,
and starts past the stop."""

import gc
import itertools
import unittest
import weakref

N = 2000


class Box:
    pass


class IsliceListDrainTests(unittest.TestCase):
    def test_counts_and_cycles(self):
        for _ in range(N):
            self.assertEqual(list(itertools.islice(itertools.count(), 5)), [0, 1, 2, 3, 4])
            self.assertEqual(list(itertools.islice(itertools.count(10, 3), 2, 6)), [16, 19, 22, 25])
            self.assertEqual(list(itertools.islice(itertools.count(), 0, 9, 4)), [0, 4, 8])
            self.assertEqual(list(itertools.islice(itertools.cycle("ab"), 5)), list("ababa"))
            self.assertEqual(list(itertools.islice(itertools.chain([1], (2, 3)), 2)), [1, 2])
            self.assertEqual(list(itertools.islice(itertools.count(), 0)), [])
            self.assertEqual(list(itertools.islice(itertools.count(), 3, 3)), [])
            self.assertEqual(list(itertools.islice(itertools.count(), 5, 2)), [])

    def test_source_left_in_place(self):
        for _ in range(N):
            c = itertools.count()
            s = itertools.islice(c, 2, 4)
            self.assertEqual(list(s), [2, 3])
            self.assertEqual(next(c), 4)
            self.assertEqual(list(s), [])
            c = itertools.count()
            self.assertEqual(list(itertools.islice(c, 5, 2)), [])
            self.assertEqual(next(c), 5)
            it = iter([1, 2, 3, 4, 5])
            self.assertEqual(list(itertools.islice(it, 3)), [1, 2, 3])
            self.assertEqual(list(it), [4, 5])
            it = iter([1, 2])
            self.assertEqual(list(itertools.islice(it, 5)), [1, 2])
            self.assertEqual(list(it), [])
            it = iter(range(10))
            self.assertEqual(list(itertools.islice(it, 1, 7, 2)), [1, 3, 5])
            # (The item skipped before the stop is taken too.)
            self.assertEqual(next(it), 7)

    def test_source_released_at_stop(self):
        b = Box()
        r = weakref.ref(b)
        s = itertools.islice(iter([b, 1, 2]), 1)
        del b
        self.assertEqual(len(list(s)), 1)
        gc.collect()
        self.assertIsNone(r())
        self.assertEqual(list(s), [])

    def test_objects(self):
        items = [Box() for _ in range(6)]
        for _ in range(N // 10):
            got = list(itertools.islice(itertools.cycle(items), 8))
            self.assertEqual(got, items + items[:2])
            self.assertTrue(all(a is b for a, b in zip(got, items + items[:2])))
            self.assertEqual(tuple(itertools.islice(itertools.count(), 3)), (0, 1, 2))


if __name__ == "__main__":
    unittest.main()
