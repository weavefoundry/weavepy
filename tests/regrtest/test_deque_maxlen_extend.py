"""`deque(items, maxlen=n)` and `d.extend(items)` of a bounded deque from a
list or tuple longer than the bound, in hot loops.

The deque must keep the last `n` items in order; items already held must
be released oldest first, before the call returns; a zero bound keeps
nothing; extending must invalidate live iterators; `extendleft` must
still trim from the right.
"""

import collections
import unittest

released = []


class Tracked:
    def __init__(self, tag):
        self.tag = tag

    def __del__(self):
        released.append(self.tag)


class DequeMaxlenExtend(unittest.TestCase):
    def test_construct(self):
        src = list(range(20))
        for i in range(3000):
            n = i % 7
            d = collections.deque(src, maxlen=n)
            self.assertEqual(list(d), src[len(src) - n:] if n else [])
            self.assertEqual(d.maxlen, n)
            t = collections.deque(tuple(src[:3]), maxlen=5)
            self.assertEqual(list(t), [0, 1, 2])

    def test_extend_existing(self):
        for i in range(2000):
            d = collections.deque([-3, -2, -1], maxlen=4)
            d.extend([0, 1])
            self.assertEqual(list(d), [-2, -1, 0, 1])
            d.extend(tuple(range(10)))
            self.assertEqual(list(d), [6, 7, 8, 9])
            d.popleft()
            d.extend([10])
            self.assertEqual(list(d), [7, 8, 9, 10])
            d.extendleft([1, 2, 3])
            self.assertEqual(list(d), [3, 2, 1, 7])
            self.assertEqual(len(d), 4)
            self.assertEqual(d[0], 3)
            self.assertEqual(d[-1], 7)

    def test_release_order(self):
        released.clear()
        d = collections.deque([Tracked(i) for i in range(3)], maxlen=3)
        d.extend([Tracked(10), Tracked(11)])
        self.assertEqual(released, [0, 1])
        d.extend((Tracked(20), Tracked(21), Tracked(22), Tracked(23)))
        self.assertEqual(released, [0, 1, 2, 10, 11, 20])
        self.assertEqual([t.tag for t in d], [21, 22, 23])

    def test_zero_and_iterators(self):
        d = collections.deque([1, 2], maxlen=0)
        d.extend([3, 4, 5])
        self.assertEqual(list(d), [])
        d = collections.deque(range(5), maxlen=3)
        it = iter(d)
        next(it)
        d.extend([7, 8, 9, 10])
        with self.assertRaises(RuntimeError):
            next(it)
        self.assertEqual(list(d), [8, 9, 10])


if __name__ == "__main__":
    unittest.main()
