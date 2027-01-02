"""SimpleQueue.get on an empty queue: Empty for a caller that won't
block, and the wait for one that will, warm and cold, from one thread and
across threads. The exception, its class and its traceback must be the
general path's."""

import queue
import threading
import unittest

N = 400


class TestEmpty(unittest.TestCase):
    def test_get_nowait(self):
        q = queue.SimpleQueue()

        def take():
            try:
                return q.get_nowait()
            except queue.Empty:
                return "empty"

        for i in range(N):
            self.assertEqual(take(), "empty")
            q.put(i)
            self.assertEqual(take(), i)
            self.assertEqual(take(), "empty")

    def test_block_false_forms(self):
        q = queue.SimpleQueue()
        for i in range(N):
            self.assertRaises(queue.Empty, q.get, False)
            self.assertRaises(queue.Empty, q.get, block=False)
            self.assertRaises(queue.Empty, q.get, 0)
            self.assertRaises(queue.Empty, q.get, False, 5)
            self.assertRaises(queue.Empty, q.get, block=False, timeout=5)

    def test_exception_object(self):
        q = queue.SimpleQueue()

        def take():
            return q.get_nowait()

        seen = []
        for i in range(N):
            try:
                take()
            except queue.Empty as e:
                self.assertIs(type(e), queue.Empty)
                self.assertEqual(e.args, ())
                self.assertEqual(str(e), "")
                self.assertIsNotNone(e.__traceback__)
                self.assertIsNone(e.__cause__)
                seen.append(e)
            else:
                self.fail("no Empty")
        self.assertEqual(len(set(map(id, seen))), N)

    def test_exception_is_catchable_as_exception(self):
        q = queue.SimpleQueue()
        n = 0
        for i in range(N):
            try:
                q.get_nowait()
            except Exception as e:
                self.assertIsInstance(e, queue.Empty)
                n += 1
        self.assertEqual(n, N)

    def test_propagates_through_frames(self):
        q = queue.SimpleQueue()

        def inner():
            return q.get_nowait()

        def middle():
            return inner()

        def outer():
            try:
                return middle()
            except queue.Empty:
                return None

        for i in range(N):
            self.assertIsNone(outer())
            q.put(i)
            self.assertEqual(outer(), i)

    def test_finally_runs(self):
        q = queue.SimpleQueue()
        log = []

        def take():
            try:
                return q.get_nowait()
            finally:
                log.append(1)

        for i in range(N):
            self.assertRaises(queue.Empty, take)
        self.assertEqual(len(log), N)

    def test_timeouts(self):
        q = queue.SimpleQueue()
        self.assertRaises(queue.Empty, q.get, True, 0.001)
        self.assertRaises(queue.Empty, q.get, timeout=0.001)
        self.assertRaises(ValueError, q.get, True, -1)
        self.assertRaises(ValueError, q.get, timeout=-1)
        q.put("x")
        self.assertEqual(q.get(timeout=1), "x")
        q.put("y")
        self.assertEqual(q.get(True, 1), "y")

    def test_order_and_sizes(self):
        q = queue.SimpleQueue()
        for i in range(N):
            q.put_nowait(i)
        self.assertEqual(q.qsize(), N)
        self.assertFalse(q.empty())
        self.assertEqual([q.get_nowait() for i in range(N)], list(range(N)))
        self.assertTrue(q.empty())
        self.assertEqual(q.qsize(), 0)
        self.assertRaises(queue.Empty, q.get_nowait)

    def test_subclass(self):
        class Q(queue.SimpleQueue):
            pass

        q = Q()
        for i in range(N):
            self.assertRaises(queue.Empty, q.get_nowait)
            q.put(i)
            self.assertEqual(q.get(), i)

    def test_subclass_with_own_get(self):
        class Q(queue.SimpleQueue):
            def get_nowait(self):
                try:
                    return super().get_nowait()
                except queue.Empty:
                    return "none"

        q = Q()
        for i in range(N):
            self.assertEqual(q.get_nowait(), "none")
            q.put(i)
            self.assertEqual(q.get_nowait(), i)


class TestWaits(unittest.TestCase):
    def test_ping_pong(self):
        a = queue.SimpleQueue()
        b = queue.SimpleQueue()

        def worker():
            while True:
                x = a.get()
                if x is None:
                    return
                b.put(x * 2)

        t = threading.Thread(target=worker)
        t.start()
        try:
            for i in range(N * 5):
                a.put(i)
                self.assertEqual(b.get(), i * 2)
        finally:
            a.put(None)
            t.join()

    def test_block_true_forms(self):
        a = queue.SimpleQueue()
        b = queue.SimpleQueue()

        def worker():
            i = 0
            while True:
                k = i % 3
                if k == 0:
                    x = a.get(True)
                elif k == 1:
                    x = a.get(block=True)
                else:
                    x = a.get(True, None)
                i += 1
                if x is None:
                    return
                b.put(x)

        t = threading.Thread(target=worker)
        t.start()
        try:
            for i in range(N * 3):
                a.put(i)
                self.assertEqual(b.get(timeout=30), i)
        finally:
            a.put(None)
            t.join()

    def test_many_getters(self):
        q = queue.SimpleQueue()
        out = queue.SimpleQueue()
        n_threads = 4
        per = 200

        def worker():
            while True:
                x = q.get()
                if x is None:
                    return
                out.put(x)

        threads = [threading.Thread(target=worker) for i in range(n_threads)]
        for t in threads:
            t.start()
        for i in range(n_threads * per):
            q.put(i)
        got = sorted(out.get(timeout=30) for i in range(n_threads * per))
        for t in threads:
            q.put(None)
        for t in threads:
            t.join()
        self.assertEqual(got, list(range(n_threads * per)))
        self.assertTrue(q.empty())

    def test_idle_worker_turns(self):
        # A pool worker's turn: a try that finds nothing, then the wait.
        q = queue.SimpleQueue()
        out = []
        idle = [0]

        def worker():
            while True:
                try:
                    x = q.get_nowait()
                except queue.Empty:
                    idle[0] += 1
                    x = q.get(block=True)
                if x is None:
                    return
                out.append(x)

        t = threading.Thread(target=worker)
        t.start()
        for i in range(N * 3):
            q.put(i)
        q.put(None)
        t.join()
        self.assertEqual(out, list(range(N * 3)))
        self.assertTrue(idle[0] >= 1)

    def test_put_then_wait_from_main(self):
        q = queue.SimpleQueue()
        done = threading.Event()

        def feeder():
            for i in range(N):
                q.put(i)
            done.set()

        t = threading.Thread(target=feeder)
        t.start()
        got = [q.get() for i in range(N)]
        t.join()
        self.assertTrue(done.is_set())
        self.assertEqual(got, list(range(N)))


if __name__ == "__main__":
    unittest.main()
