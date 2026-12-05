"""`heapq.heappush` and `heappop` on heaps of plain items.

When every comparison a push or pop makes is between plain numbers,
strings, or tuples that differ at such a pair, both run their
comparisons first and then move the items. The heap's layout after each
call, the item returned, and what happens with items that only their own
`__lt__` orders, items that can't be ordered, and NaNs must all match
the pure-Python algorithm exactly.
"""

import heapq
import random
import unittest


def ref_siftdown(heap, startpos, pos):
    newitem = heap[pos]
    while pos > startpos:
        parentpos = (pos - 1) >> 1
        parent = heap[parentpos]
        if newitem < parent:
            heap[pos] = parent
            pos = parentpos
            continue
        break
    heap[pos] = newitem


def ref_siftup(heap, pos):
    endpos = len(heap)
    startpos = pos
    newitem = heap[pos]
    childpos = 2 * pos + 1
    while childpos < endpos:
        rightpos = childpos + 1
        if rightpos < endpos and not heap[childpos] < heap[rightpos]:
            childpos = rightpos
        heap[pos] = heap[childpos]
        pos = childpos
        childpos = 2 * pos + 1
    heap[pos] = newitem
    ref_siftdown(heap, startpos, pos)


def ref_push(heap, item):
    heap.append(item)
    ref_siftdown(heap, 0, len(heap) - 1)


def ref_pop(heap):
    lastelt = heap.pop()
    if heap:
        returnitem = heap[0]
        heap[0] = lastelt
        ref_siftup(heap, 0)
        return returnitem
    return lastelt


class Key:
    def __init__(self, v):
        self.v = v

    def __lt__(self, other):
        return self.v < other.v

    def __eq__(self, other):
        return self.v == other.v

    def __repr__(self):
        return f"Key({self.v})"


class HeapLeafHalfTests(unittest.TestCase):
    def run_mix(self, make, seed):
        rng = random.Random(seed)
        for _ in range(60):
            h, r = [], []
            for _ in range(rng.randrange(1, 120)):
                if rng.random() < 0.6 or not h:
                    item = make(rng)
                    heapq.heappush(h, item)
                    ref_push(r, item)
                else:
                    self.assertEqual(heapq.heappop(h), ref_pop(r))
                self.assertEqual(h, r)
            while h:
                self.assertEqual(heapq.heappop(h), ref_pop(r))
            self.assertEqual(r, [])

    def test_ints(self):
        self.run_mix(lambda rng: rng.randrange(-20, 20), 1)

    def test_floats_and_mixed_numbers(self):
        self.run_mix(lambda rng: rng.choice([rng.random(), 1, True, -2, 0.5]), 2)

    def test_strings(self):
        self.run_mix(lambda rng: rng.choice("abcde") * rng.randrange(1, 3), 3)

    def test_tuples(self):
        self.run_mix(lambda rng: (rng.randrange(4), rng.randrange(50), "x"), 4)

    def test_instances(self):
        self.run_mix(lambda rng: Key(rng.randrange(10)), 5)

    def test_mixed_tuples_and_instances(self):
        self.run_mix(lambda rng: (rng.randrange(3), Key(rng.randrange(5))), 6)

    def test_unorderable_item(self):
        h = [1, 2, 3]
        with self.assertRaises(TypeError):
            heapq.heappush(h, "x")
        # (The item went in before the comparison failed, as in CPython.)
        self.assertEqual(h, [1, 2, 3, "x"])
        h = [1, "a", 2]
        with self.assertRaises(TypeError):
            heapq.heappop(h)
        with self.assertRaises(IndexError):
            heapq.heappop([])
        with self.assertRaises(TypeError):
            heapq.heappush((), 1)

    def test_nans(self):
        nan = float("nan")
        h, r = [], []
        for x in [3, nan, 1, 2, nan, 0.5, (1, nan), (1, 2)][:6]:
            heapq.heappush(h, x)
            ref_push(r, x)
        self.assertEqual(repr(h), repr(r))
        self.assertEqual(repr([heapq.heappop(h) for _ in range(6)]),
                         repr([ref_pop(r) for _ in range(6)]))
        h = [(1, nan)]
        heapq.heappush(h, (1, nan))
        heapq.heappush(h, (0, 0))
        self.assertEqual(h[0], (0, 0))

    def test_hot_small_heaps(self):
        for i in range(3000):
            h = []
            heapq.heappush(h, 3)
            heapq.heappush(h, 1)
            heapq.heappush(h, 2)
            self.assertEqual(heapq.heappop(h), 1)
            self.assertEqual(h, [2, 3])
            self.assertEqual(heapq.heappop(h), 2)
            self.assertEqual(heapq.heappop(h), 3)


if __name__ == "__main__":
    unittest.main()
