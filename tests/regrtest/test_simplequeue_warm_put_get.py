"""queue.SimpleQueue put and get in warm loops: FIFO order, an empty
queue's Empty, a subclass, keywords, a getter parked on the wake gate
that a later put must wake, and several producers and consumers."""

import queue
import threading
import unittest

N = 2000


class SimpleQueueTest(unittest.TestCase):
    def test_fifo(self):
        q = queue.SimpleQueue()
        for i in range(N):
            q.put(i)
            q.put(i + 1)
            self.assertEqual(q.get(), i)
            self.assertEqual(q.get(), i + 1)
            self.assertTrue(q.empty())
        self.assertEqual(q.qsize(), 0)

    def test_empty_raises(self):
        q = queue.SimpleQueue()
        for _ in range(200):
            with self.assertRaises(queue.Empty):
                q.get(block=False)
            with self.assertRaises(queue.Empty):
                q.get(timeout=0)
            with self.assertRaises(queue.Empty):
                q.get_nowait()

    def test_keywords_and_nowait(self):
        q = queue.SimpleQueue()
        for i in range(N):
            q.put(i, block=False, timeout=None)
            q.put_nowait(-i)
            self.assertEqual(q.get(block=True), i)
            self.assertEqual(q.get_nowait(), -i)

    def test_subclass(self):
        class Q(queue.SimpleQueue):
            pass

        q = Q()
        for i in range(N):
            q.put((i, "x"))
            self.assertEqual(q.get(), (i, "x"))

    def test_parked_getter_woken(self):
        q = queue.SimpleQueue()
        got = []
        ready = threading.Event()

        def getter():
            ready.set()
            for _ in range(50):
                got.append(q.get(timeout=30))

        t = threading.Thread(target=getter)
        t.start()
        ready.wait()
        for i in range(50):
            q.put(i)
        t.join(30)
        self.assertFalse(t.is_alive())
        self.assertEqual(got, list(range(50)))

    def test_producers_and_consumers(self):
        q = queue.SimpleQueue()
        out = []
        lock = threading.Lock()

        def consume():
            while (item := q.get(timeout=30)) is not None:
                with lock:
                    out.append(item)

        def produce(base):
            for i in range(300):
                q.put(base + i)

        cs = [threading.Thread(target=consume) for _ in range(3)]
        ps = [threading.Thread(target=produce, args=(k * 1000,)) for k in range(3)]
        for t in cs + ps:
            t.start()
        for t in ps:
            t.join(30)
        for _ in cs:
            q.put(None)
        for t in cs:
            t.join(30)
        self.assertEqual(sorted(out), sorted(k * 1000 + i for k in range(3) for i in range(300)))


if __name__ == "__main__":
    unittest.main()
