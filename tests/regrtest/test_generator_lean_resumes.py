"""A generator suspended where its compiled body has resumed before takes
a short path back in: one that asks only what can change between two
resumes. Everything else about a resume stays as the general path has
it: values sent in, exceptions thrown in, a body that stops partway, a
frame someone looked at, re-entry, and the order things are released."""

import gc
import sys
import unittest
import weakref

N = 400


def count(n):
    for i in range(n):
        yield i


def two_points(n):
    for i in range(n):
        yield i
        yield -i


def six_points(n):
    for i in range(n):
        yield i
        yield i + 10
        yield i + 20
        yield i + 30
        yield i + 40
        yield i + 50


def echo():
    got = None
    while True:
        got = yield got


def guarded(log):
    try:
        for i in range(1000):
            yield i
    finally:
        log.append("closed")


def catches(n):
    for i in range(n):
        try:
            yield i
        except ValueError as e:
            yield ("caught", str(e))


def delegating(n):
    yield from count(n)
    yield "after"


def calls_out(n, f):
    for i in range(n):
        yield f(i)


def returns_value(n):
    for i in range(n):
        yield i
    return "done"


class GeneratorLeanResumes(unittest.TestCase):
    def test_plain_loop(self):
        for _ in range(N):
            got = []
            for v in count(10):
                got.append(v)
        self.assertEqual(got, list(range(10)))

    def test_two_resume_points(self):
        for _ in range(N):
            got = []
            for v in two_points(4):
                got.append(v)
        self.assertEqual(got, [0, 0, 1, -1, 2, -2, 3, -3])

    def test_more_resume_points_than_the_table_keeps(self):
        for _ in range(N):
            got = []
            for v in six_points(3):
                got.append(v)
        self.assertEqual(got, [i + k for i in range(3) for k in (0, 10, 20, 30, 40, 50)])
        a, b = six_points(2), six_points(2)
        mixed = []
        for _ in range(6):
            mixed.append((next(a), next(b), next(b)))
        self.assertEqual(mixed[0], (0, 0, 10))
        self.assertEqual(mixed[-1], (50, 41, 51))
        self.assertEqual(next(b, "end"), "end")

    def test_next_calls(self):
        for _ in range(N):
            g = count(3)
            got = (next(g), next(g), next(g), next(g, "end"), next(g, "end"))
        self.assertEqual(got, (0, 1, 2, "end", "end"))

    def test_stop_iteration_value(self):
        for _ in range(N):
            g = returns_value(2)
            next(g)
            next(g)
            with self.assertRaises(StopIteration) as cm:
                next(g)
        self.assertEqual(cm.exception.value, "done")

    def test_send_between_nexts(self):
        for _ in range(N):
            g = echo()
            got = [next(g), g.send(1), next(g), g.send("x"), next(g), next(g)]
        self.assertEqual(got, [None, 1, None, "x", None, None])

    def test_throw_between_nexts(self):
        for _ in range(N):
            g = catches(5)
            got = [next(g), next(g), g.throw(ValueError("boom")), next(g), next(g)]
        self.assertEqual(got, [0, 1, ("caught", "boom"), 2, 3])

    def test_close_runs_finally(self):
        for _ in range(N):
            log = []
            g = guarded(log)
            for v in g:
                if v == 5:
                    break
            self.assertEqual(log, [])
            g.close()
            self.assertEqual(log, ["closed"])
            self.assertEqual(next(g, "end"), "end")

    def test_dropped_generator_runs_finally(self):
        for _ in range(50):
            log = []
            g = guarded(log)
            next(g)
            next(g)
            del g
            gc.collect()
            self.assertEqual(log, ["closed"])

    def test_reentry_inside_the_loop(self):
        for _ in range(N):
            g = count(10)
            got = []
            for v in g:
                got.append((v, next(g, None)))
        self.assertEqual(got, [(0, 1), (2, 3), (4, 5), (6, 7), (8, 9)])

    def test_running_generator_refuses_reentry(self):
        def selfish():
            for i in range(3):
                try:
                    next(me)
                except ValueError as e:
                    yield str(e)

        for _ in range(50):
            me = selfish()
            got = list(me)
        self.assertEqual(got, ["generator already executing"] * 3)

    def test_frame_looked_at_midway(self):
        for _ in range(N):
            g = count(6)
            got = [next(g), next(g)]
            f = g.gi_frame
            self.assertEqual(f.f_locals["i"], 1)
            got += [next(g), next(g)]
            self.assertEqual(g.gi_frame.f_locals["i"], 3)
            got += list(g)
            self.assertIsNone(g.gi_frame)
        self.assertEqual(got, [0, 1, 2, 3, 4, 5])

    def test_state_flags(self):
        g = count(3)
        for _ in range(N):
            g = count(3)
            self.assertFalse(g.gi_running)
            self.assertFalse(g.gi_suspended)
            next(g)
            next(g)
            self.assertTrue(g.gi_suspended)
            self.assertFalse(g.gi_running)
            list(g)
            self.assertFalse(g.gi_suspended)

    def test_yield_from(self):
        for _ in range(N):
            got = []
            for v in delegating(3):
                got.append(v)
        self.assertEqual(got, [0, 1, 2, "after"])

    def test_body_that_calls_python(self):
        def twice(x):
            return x * 2

        for _ in range(N):
            got = []
            for v in calls_out(5, twice):
                got.append(v)
        self.assertEqual(got, [0, 2, 4, 6, 8])

    def test_body_that_raises(self):
        def fussy(x):
            if x == 3:
                raise KeyError(x)
            return x

        for _ in range(N):
            g = calls_out(5, fussy)
            got = []
            with self.assertRaises(KeyError):
                for v in g:
                    got.append(v)
            self.assertEqual(next(g, "end"), "end")
        self.assertEqual(got, [0, 1, 2])

    def test_nested_generators(self):
        def outer(n):
            for i in range(n):
                total = 0
                for v in count(i):
                    total += v
                yield total

        for _ in range(N):
            got = []
            for v in outer(6):
                got.append(v)
        self.assertEqual(got, [0, 0, 1, 3, 6, 10])

    def test_interleaved_generators(self):
        for _ in range(N):
            a, b = count(5), two_points(3)
            got = []
            for x in a:
                got.append((x, next(b, None)))
        self.assertEqual(got, [(0, 0), (1, 0), (2, 1), (3, -1), (4, 2)])

    def test_recursive_generator(self):
        def walk(node):
            yield node[0]
            for child in node[1]:
                for v in walk(child):
                    yield v

        tree = (1, [(2, [(4, []), (5, [])]), (3, [(6, [(7, [])])])])
        for _ in range(N):
            got = []
            for v in walk(tree):
                got.append(v)
        self.assertEqual(got, [1, 2, 4, 5, 3, 6, 7])

    def test_deep_recursion_raises(self):
        def deep(n):
            if n:
                for v in deep(n - 1):
                    yield v
            yield n

        self.assertEqual(sum(deep(50)), sum(range(51)))
        with self.assertRaises(RecursionError):
            for _ in deep(sys.getrecursionlimit() + 50):
                pass

    def test_yielded_values_are_released(self):
        class Node:
            pass

        def makes(n):
            for _ in range(n):
                yield Node()

        for _ in range(50):
            refs = []
            for v in makes(8):
                refs.append(weakref.ref(v))
            del v
            gc.collect()
            self.assertEqual(sum(r() is not None for r in refs), 0)

    def test_locals_survive_between_resumes(self):
        def running_total(xs):
            total = 0
            seen = []
            for x in xs:
                total += x
                seen.append(x)
                yield total, len(seen)

        for _ in range(N):
            got = []
            for pair in running_total([5, 6, 7]):
                got.append(pair)
        self.assertEqual(got, [(5, 1), (11, 2), (18, 3)])

    def test_exception_state_across_yields(self):
        def inside_handler():
            try:
                raise ValueError("inner")
            except ValueError:
                yield sys.exception() is not None
                yield type(sys.exception()).__name__
            yield sys.exception()

        for _ in range(N):
            got = []
            for v in inside_handler():
                got.append(v)
        self.assertEqual(got, [True, "ValueError", None])

    def test_consumer_in_a_handler(self):
        def sees():
            for _ in range(3):
                yield type(sys.exception()).__name__

        for _ in range(N):
            got = []
            try:
                raise KeyError("outer")
            except KeyError:
                for v in sees():
                    got.append(v)
        self.assertEqual(got, ["KeyError"] * 3)

    def test_trace_function_sees_resumes(self):
        events = []

        def tracer(frame, event, arg):
            if frame.f_code is count.__code__:
                events.append(event)
            return tracer

        for v in count(3):
            pass
        for _ in range(N):
            for v in count(3):
                pass
        g = count(2)
        next(g)
        sys.settrace(tracer)
        try:
            rest = list(g)
        finally:
            sys.settrace(None)
        self.assertEqual(rest, [1])
        self.assertIn("call", events)
        self.assertIn("return", events)

    def test_threads_share_a_generator_in_turn(self):
        import threading

        g = count(200)
        got = []
        lock = threading.Lock()

        def pull():
            while True:
                with lock:
                    v = next(g, None)
                    if v is None:
                        return
                    got.append(v)

        threads = [threading.Thread(target=pull) for _ in range(4)]
        for t in threads:
            t.start()
        for t in threads:
            t.join()
        self.assertEqual(got, list(range(200)))


if __name__ == "__main__":
    unittest.main()
