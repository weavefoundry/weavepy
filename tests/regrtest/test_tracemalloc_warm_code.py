"""`tracemalloc` sees the allocations of code that has run long enough to
be compiled or evaluated without a frame: every allocation gets a trace,
and its traceback lists the same frames as on a function's first call,
whether the function warmed up before tracing started or under it. Code
goes back to its fast paths once tracing stops."""
import sys
import tracemalloc
import unittest

SIZE = 200_000


def alloc(n):
    return b"x" * n            # line A


def via(n):
    return alloc(n)            # line B


def churn(k):
    o = None
    for i in range(k):
        o = via(SIZE + i)      # line C
    return o


def lines():
    def at(f, marker):
        code = f.__code__
        import inspect
        src, start = inspect.getsourcelines(f)
        for i, line in enumerate(src):
            if marker in line:
                return start + i
        raise AssertionError(marker)

    return at(alloc, "# line A"), at(via, "# line B"), at(churn, "# line C")


def frames(obj):
    tb = tracemalloc.get_object_traceback(obj)
    if tb is None:
        return None
    return [(f.filename == __file__, f.lineno) for f in tb]


class WarmCode(unittest.TestCase):
    def setUp(self):
        tracemalloc.stop()

    def tearDown(self):
        tracemalloc.stop()

    def test_traces_at_every_heat(self):
        a, b, c = lines()
        want = [(True, c), (True, b), (True, a)]
        tracemalloc.start(3)
        for k in (1, 10, 300, 3000, 30000):
            with self.subTest(calls=k):
                obj = churn(k)
                self.assertEqual(frames(obj), want)
                size = tracemalloc.get_traced_memory()[0]
                self.assertGreaterEqual(size, len(obj))

    def test_code_warmed_before_tracing(self):
        a, b, c = lines()
        churn(30000)
        self.assertFalse(tracemalloc.is_tracing())
        tracemalloc.start(2)
        obj = churn(50)
        self.assertEqual(frames(obj), [(True, b), (True, a)])
        tracemalloc.stop()
        self.assertIsNone(tracemalloc.get_object_traceback(churn(50)))
        tracemalloc.start(1)
        obj = churn(3000)
        self.assertEqual(frames(obj), [(True, a)])

    def test_tracing_started_inside_a_hot_loop(self):
        a, b, c = lines()

        def loop(n, at):
            kept = []
            for i in range(n):
                if i == at:
                    tracemalloc.start(1)
                if i >= at:
                    kept.append(alloc(SIZE + i))
            return kept

        kept = loop(20000, 19990)
        self.assertEqual(len(kept), 10)
        for obj in kept:
            self.assertEqual(frames(obj), [(True, a)])

    def test_results_unchanged_after_stop(self):
        tracemalloc.start()
        self.assertEqual(len(churn(2000)), SIZE + 1999)
        tracemalloc.stop()
        self.assertEqual(len(churn(20000)), SIZE + 19999)
        self.assertEqual(sum(len(via(i)) for i in range(5000)), sum(range(5000)))


if __name__ == "__main__":
    unittest.main()
