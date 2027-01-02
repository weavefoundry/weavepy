"""`heapq` over tuple entries (`(priority, count, item)`): the in-place
comparison of leading ints, floats and strs matches the full one, ties
fall through to later items (and to their `__lt__`), NaNs and mixed
kinds take the full comparison, and an item's `__lt__` may still change
the heap."""

import heapq
import random
import unittest

N = 200


class Task:
    def __init__(self, name):
        self.name = name
        self.compared = 0

    def __lt__(self, other):
        self.compared += 1
        return self.name < other.name

    def __eq__(self, other):
        return isinstance(other, Task) and self.name == other.name

    __hash__ = None


def drain(h):
    out = []
    while h:
        out.append(heapq.heappop(h))
    return out


class HeapTupleTests(unittest.TestCase):
    def test_matches_sorted(self):
        rng = random.Random(7)
        for _ in range(N):
            rows = [
                (rng.randrange(5), rng.random(), rng.choice("abc"), i)
                for i in range(40)
            ]
            h = []
            for r in rows:
                heapq.heappush(h, r)
            self.assertEqual(drain(h), sorted(rows))
            h = list(rows)
            heapq.heapify(h)
            self.assertEqual(drain(h), sorted(rows))

    def test_prefix_and_length(self):
        rows = [(1, 2), (1,), (1, 2, 3), (), (0, 9), (1, 2, 0)]
        for _ in range(N):
            h = []
            for r in rows:
                heapq.heappush(h, r)
            self.assertEqual(drain(h), sorted(rows))

    def test_ties_reach_item_lt(self):
        for _ in range(N):
            a, b, c = Task("a"), Task("b"), Task("c")
            h = []
            for t in (c, a, b):
                heapq.heappush(h, (1, t))
            self.assertEqual([t.name for _, t in drain(h)], ["a", "b", "c"])
            self.assertGreater(a.compared + b.compared + c.compared, 0)

    def test_counter_breaks_ties_before_items(self):
        for _ in range(N):
            tasks = [Task(n) for n in "zyxw"]
            h = []
            for i, t in enumerate(tasks):
                heapq.heappush(h, (5, i, t))
            self.assertEqual([t.name for _, _, t in drain(h)], list("zyxw"))
            self.assertEqual(sum(t.compared for t in tasks), 0)

    def test_unorderable_items_raise(self):
        h = []
        heapq.heappush(h, (1, {"a": 1}))
        with self.assertRaises(TypeError):
            heapq.heappush(h, (1, {"b": 2}))
        h = [(1, "a")]
        with self.assertRaises(TypeError):
            heapq.heappush(h, (1, 2))

    def test_mixed_numbers_and_bools(self):
        rows = [(1, "a"), (1.0, "b"), (True, "c"), (0.5, "d"), (2, "e"), (False, "f")]
        for _ in range(N):
            h = []
            for r in rows:
                heapq.heappush(h, r)
            got = drain(h)
            self.assertEqual([r[0] for r in got], [False, 0.5, 1, 1, 1, 2])
            self.assertEqual(sorted(r[1] for r in got[2:5]), ["a", "b", "c"])

    def test_nan_entries(self):
        nan = float("nan")
        for _ in range(N):
            # The same NaN object is "equal" to itself inside a tuple.
            h = []
            heapq.heappush(h, (nan, 2))
            heapq.heappush(h, (nan, 1))
            self.assertEqual(heapq.heappop(h)[1], 1)
            self.assertEqual((nan, 1) < (nan, 2), True)
            self.assertEqual((float("nan"), 1) < (float("nan"), 2), False)

    def test_big_ints_and_strs(self):
        rows = [(10**30, "x"), (10**30, "w"), (-(10**30), "y"), (3, "é"), (3, "e")]
        for _ in range(N):
            h = list(rows)
            heapq.heapify(h)
            self.assertEqual(drain(h), sorted(rows))

    def test_item_lt_that_mutates_the_heap(self):
        h = []

        class Evil:
            def __lt__(self, other):
                h.clear()
                return True

        heapq.heappush(h, (1, Evil()))
        heapq.heappush(h, (0, Evil()))
        with self.assertRaises((IndexError, RuntimeError)):
            for _ in range(8):
                heapq.heappush(h, (1, Evil()))

    def test_merge_nsmallest_replace(self):
        rows = [(i % 4, -i) for i in range(30)]
        for _ in range(N):
            self.assertEqual(heapq.nsmallest(5, rows), sorted(rows)[:5])
            self.assertEqual(heapq.nlargest(5, rows), sorted(rows, reverse=True)[:5])
            h = list(rows)
            heapq.heapify(h)
            self.assertEqual(heapq.heapreplace(h, (9, 9)), (0, -28))
            self.assertEqual(heapq.heappushpop(h, (-1, 0)), (-1, 0))
            self.assertEqual(
                list(heapq.merge(sorted(rows[:10]), sorted(rows[10:]))), sorted(rows)
            )


if __name__ == "__main__":
    unittest.main()
