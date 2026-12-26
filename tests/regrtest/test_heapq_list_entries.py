"""heapq over list entries (heapq.merge's [value, order, next]) and
bound __next__ reads of native iterators in compiled code."""

import heapq
import unittest
from itertools import count


class HeapqListEntriesTest(unittest.TestCase):
    def test_merge(self):
        a, b, c = [1, 4, 7, 7], [2, 5, 8], [0, 7, 9]
        for _ in range(3000):
            got = list(heapq.merge(a, b, c))
        self.assertEqual(got, sorted(a + b + c))
        for _ in range(300):
            got = list(heapq.merge(a, b, reverse=True, key=lambda x: -x))
        self.assertEqual(got, [1, 2, 4, 5, 7, 7, 8])
        self.assertEqual(list(heapq.merge(["b", "d"], ["a", "c"])),
                         ["a", "b", "c", "d"])
        self.assertEqual(list(heapq.merge([1.5, 2], [1, 2.5])),
                         [1, 1.5, 2, 2.5])

    def test_list_heap_entries(self):
        for _ in range(300):
            h = []
            for i, v in enumerate([5, 3, 5, 1, 4, 1]):
                heapq.heappush(h, [v, i])
            out = [heapq.heappop(h) for _ in range(len(h))]
        self.assertEqual(out, [[1, 3], [1, 5], [3, 1], [4, 4], [5, 0], [5, 2]])
        h = [[2, "b"], [1, "a"], [1, "a", 0], [1]]
        heapq.heapify(h)
        self.assertEqual([heapq.heappop(h) for _ in range(4)],
                         [[1], [1, "a"], [1, "a", 0], [2, "b"]])

    def test_nan_and_mixed(self):
        nan = float("nan")
        h = [[nan, 1], [nan, 0]]
        heapq.heapify(h)
        self.assertEqual([e[1] for e in h], [0, 1])
        h = [[float("inf") - float("inf"), 1], [float("inf") * 0, 0]]
        heapq.heapify(h)
        self.assertEqual([e[1] for e in h], [0, 1])
        h = [[float("nan"), 1], [1.0, 0], [0.5, 2]]
        heapq.heapify(h)
        self.assertEqual([e[1] for e in h], [2, 0, 1])
        h = [[1, 2], [1, (3,)]]
        with self.assertRaises(TypeError):
            heapq.heapify(h)
            heapq.heappop(h)
            heapq.heappush(h, [1, "x"])
            heapq.heappop(h)

    def test_entry_with_custom_lt(self):
        class K:
            def __init__(self, v):
                self.v = v

            def __lt__(self, o):
                return self.v > o.v

        h = []
        for v in [1, 3, 2]:
            heapq.heappush(h, [K(v), v])
        self.assertEqual([heapq.heappop(h)[1] for _ in range(3)], [3, 2, 1])

    def test_bound_next(self):
        def drain(it):
            nxt = it.__next__
            out = []
            for _ in range(3):
                out.append(nxt())
            return out

        for _ in range(3000):
            r = drain(iter([1, 2, 3, 4]))
        self.assertEqual(r, [1, 2, 3])
        self.assertEqual(drain(iter((5, 6, 7))), [5, 6, 7])
        self.assertEqual(drain(iter("abc")), ["a", "b", "c"])
        self.assertEqual(drain(count(3)), [3, 4, 5])
        self.assertEqual(drain(iter(range(9))), [0, 1, 2])
        self.assertEqual(drain(iter({1: 1, 2: 2, 3: 3})), [1, 2, 3])
        it = iter([1])
        nxt = it.__next__
        self.assertIs(nxt.__self__, it)
        self.assertEqual(nxt(), 1)
        with self.assertRaises(StopIteration):
            nxt()


if __name__ == "__main__":
    unittest.main()
