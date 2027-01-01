"""Queues, heaps, and thread pools while `faulthandler` watches the time.

`faulthandler.dump_traceback_later` has a thread of its own that may read
the interpreter's state at any time, so containers take their locks from
then on.  What they answer is the same.
"""

import collections
import concurrent.futures
import faulthandler
import heapq
import queue
import threading
import unittest


class Watched(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        faulthandler.dump_traceback_later(3600)

    @classmethod
    def tearDownClass(cls):
        faulthandler.cancel_dump_traceback_later()

    def test_an_item_that_waits_is_there(self):
        q = queue.SimpleQueue()
        for i in range(50):
            q.put(i)
            self.assertEqual(q.qsize(), 1)
            self.assertEqual(q.get_nowait(), i)
            self.assertRaises(queue.Empty, q.get_nowait)
            self.assertTrue(q.empty())
        for i in range(5):
            q.put(i)
        self.assertEqual([q.get(timeout=5) for _ in range(5)], list(range(5)))

    def test_a_pool_starts_a_thread_for_each_waiting_job(self):
        for _ in range(20):
            with concurrent.futures.ThreadPoolExecutor(max_workers=3) as pool:
                met = threading.Barrier(3)
                jobs = [pool.submit(met.wait, 60) for _ in range(3)]
                self.assertEqual(sorted(j.result(60) for j in jobs), [0, 1, 2])

    def test_deques(self):
        d = collections.deque(maxlen=3)
        for i in range(10):
            d.append(i)
        self.assertEqual(list(d), [7, 8, 9])
        d.appendleft("a")
        self.assertEqual(list(d), ["a", 7, 8])
        self.assertEqual((d.pop(), d.popleft(), len(d)), (8, "a", 1))
        d.extend("xyz")
        self.assertEqual(list(d), ["x", "y", "z"])
        d.clear()
        self.assertRaisesRegex(IndexError, "pop from an empty deque", d.pop)
        self.assertRaisesRegex(
            IndexError, "pop from an empty deque", d.popleft)

    def test_heaps(self):
        values = [(i * 7919) % 101 for i in range(300)]
        h = []
        for v in values:
            heapq.heappush(h, v)
        self.assertEqual([heapq.heappop(h) for _ in values], sorted(values))
        h = [str(v) for v in values]
        heapq.heapify(h)
        self.assertEqual(heapq.heapreplace(h, "zz"), "0")
        self.assertEqual(heapq.heappushpop(h, ""), "")
        got = [heapq.heappop(h) for _ in range(len(h))]
        self.assertEqual(got, sorted(map(str, values))[1:] + ["zz"])


if __name__ == "__main__":
    unittest.main()
