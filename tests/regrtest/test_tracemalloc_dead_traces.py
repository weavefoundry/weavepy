"""Objects that die while `tracemalloc` traces them are freed as they die:
a loop that builds and discards large `bytes` doesn't hold their memory
until the next query, and the traced peak stays near one object's size,
not the sum of every object the loop built."""
import tracemalloc
import unittest

SIZE = 1_000_000


def build(n):
    return b"x" * n


def churn(k):
    o = None
    for i in range(k):
        o = build(SIZE + i)
    return o


class DeadTraces(unittest.TestCase):
    def tearDown(self):
        tracemalloc.stop()

    def test_peak_stays_near_one_object(self):
        tracemalloc.start(1)
        churn(500)
        current, peak = tracemalloc.get_traced_memory()
        # 500 MB were built; at most a few are alive at once, plus the
        # slack a lazy sweep may leave.
        self.assertLess(peak, 64 * SIZE)
        self.assertLess(current, 64 * SIZE)

    def test_live_objects_still_counted(self):
        tracemalloc.start(1)
        kept = [build(SIZE) for _ in range(40)]
        current, peak = tracemalloc.get_traced_memory()
        self.assertGreaterEqual(current, 40 * SIZE)
        self.assertGreaterEqual(peak, 40 * SIZE)
        churn(200)
        self.assertGreaterEqual(tracemalloc.get_traced_memory()[0], 40 * SIZE)
        del kept
        self.assertLess(tracemalloc.get_traced_memory()[0], 4 * SIZE)


if __name__ == "__main__":
    unittest.main()
