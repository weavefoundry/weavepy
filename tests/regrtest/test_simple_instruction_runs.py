"""Runs of simple instructions, and what must stop them.

With frames never compiled (WEAVEPY_FRAME_JIT=0) an interpreter loop keeps
its state in registers over loads, stores, branches and arithmetic on
machine numbers. Everything here runs such code long enough to get there
and then hands it something the fast path can't take.
"""
import gc
import math
import signal
import sys
import threading
import time
import unittest
import weakref

N = 400


class Slots:
    __slots__ = ("a", "b")

    def __init__(self, a, b):
        self.a = a
        self.b = b


class Plain:
    k = 7

    def __init__(self, a, b):
        self.a = a
        self.b = b


class Numbers(unittest.TestCase):
    def test_overflow(self):
        def f(x, y, n):
            for i in range(n):
                x = x + y
            return x
        self.assertEqual(f(1, 1, N), N + 1)
        self.assertEqual(f(2**62, 2**55, N), 2**62 + N * 2**55)

        def g(x, n):
            r = 1
            for i in range(n):
                r = r * x
            return r
        self.assertEqual(g(3, N), 3**N)
        self.assertEqual(g(-1, N + 1), -1)

        def h(x, n):
            for i in range(n):
                x = x - 2**55
            return x
        self.assertEqual(h(-2**62, N), -2**62 - N * 2**55)

    def test_shifts(self):
        def f(x, s):
            r = 0
            for i in range(N):
                r = x << s
            return r
        self.assertEqual(f(1, 3), 8)
        self.assertEqual(f(1, 62), 2**62)
        self.assertEqual(f(1, 63), 2**63)
        self.assertEqual(f(-1, 63), -2**63)
        self.assertEqual(f(-1, 64), -2**64)
        self.assertEqual(f(5, 200), 5 * 2**200)
        self.assertEqual(f(0, 1000), 0)
        with self.assertRaises(ValueError):
            f(1, -1)

        def g(x, s):
            r = 0
            for i in range(N):
                r = x >> s
            return r
        self.assertEqual(g(-9, 1), -5)
        self.assertEqual(g(-1, 63), -1)
        self.assertEqual(g(-1, 64), -1)
        self.assertEqual(g(7, 64), 0)
        self.assertEqual(g(7, 2**70), 0)
        with self.assertRaises(ValueError):
            g(1, -1)

    def test_division(self):
        def f(a, b):
            q = r = 0
            for i in range(N):
                q = a // b
                r = a % b
            return q, r
        for a in (7, -7, 0, 2**62, -2**63, 2**70):
            for b in (1, -1, 2, -2, 3, -3, 2**62):
                q, r = f(a, b)
                self.assertEqual(q * b + r, a)
                self.assertTrue(r == 0 or (r < 0) == (b < 0))
                self.assertLess(abs(r), abs(b))
        self.assertEqual(f(-2**63, -1), (2**63, 0))
        with self.assertRaises(ZeroDivisionError):
            f(1, 0)
        self.assertEqual(f(7.5, 2.0), (3.0, 1.5))
        self.assertEqual(f(-7.5, 2.0), (-4.0, 0.5))
        with self.assertRaises(ZeroDivisionError):
            f(1.0, 0.0)

        def g(a, b):
            r = 0
            for i in range(N):
                r = a / b
            return r
        self.assertEqual(g(7, 2), 3.5)
        self.assertEqual(g(2**62, 1), float(2**62))
        self.assertEqual(g(2**53 + 1, 1), float(2**53 + 1))
        self.assertEqual(g(10**18 + 1, 10**18 - 1), (10**18 + 1) / (10**18 - 1))
        with self.assertRaises(ZeroDivisionError):
            g(1, 0)

    def test_signed_zero_and_nan(self):
        nan = math.nan

        def f(a, b):
            r = []
            for i in range(N):
                r = (a < b, a <= b, a == b, a != b, a > b, a >= b)
            return r
        self.assertEqual(f(nan, nan), (False, False, False, True, False, False))
        self.assertEqual(f(nan, 1), (False, False, False, True, False, False))
        self.assertEqual(f(0.0, -0.0), (False, True, True, False, False, True))
        self.assertEqual(f(1, 1.5), (True, True, False, True, False, False))
        self.assertEqual(f(2**53 + 1, float(2**53)),
                         (False, False, False, True, True, True))
        self.assertEqual(f(True, 1), (False, True, True, False, False, True))

        def g(a, b):
            r = 0
            for i in range(N):
                r = a % b
            return math.copysign(1, r)
        self.assertEqual(g(-0.0, 1.0), 1.0)
        self.assertEqual(g(0.0, -1.0), -1.0)

        def h(x):
            n = 0
            for i in range(N):
                if x:
                    n = n + 1
            return n
        self.assertEqual(h(nan), N)
        self.assertEqual(h(-0.0), 0)

    def test_bools(self):
        def f(a, b):
            r = None
            for i in range(N):
                r = (a & b, a | b, a ^ b, a + b, not a)
            return r
        r = f(True, False)
        self.assertEqual([type(x) for x in r], [bool, bool, bool, int, bool])
        self.assertEqual(r, (False, True, True, 1, False))
        r = f(6, 3)
        self.assertEqual(r, (2, 7, 5, 9, False))
        r = f(True, 2)
        self.assertEqual([type(x) for x in r], [int, int, int, int, bool])


class Values(unittest.TestCase):
    def test_unbound(self):
        def f(n, k):
            for i in range(n):
                if i == k:
                    del x
                else:
                    x = i
                y = x
            return y
        self.assertEqual(f(N, -1), N - 1)
        with self.assertRaises(UnboundLocalError):
            f(N, N - 2)

    def test_dies_where_stored(self):
        # The old value is finalized before the next instruction.
        log = []

        class T:
            def __init__(self, i):
                self.i = i

            def __del__(self):
                log.append(self.i)

        def f(xs):
            v = None
            while xs:
                v = xs.pop(0)
                log.append("got")
            v = None
            log.append("end")
        f([T(i) for i in range(200)])
        want = ["got"]
        for i in range(199):
            want += [i, "got"]
        want += [199, "end"]
        self.assertEqual(log, want)

    def test_weakref_cleared_on_store(self):
        class T:
            pass

        def f(n):
            dead = 0
            for i in range(n):
                a = T()
                r = weakref.ref(a)
                a = None
                if r() is None:
                    dead = dead + 1
            return dead
        self.assertEqual(f(N), N)

    def test_swap_and_copy(self):
        def f(n):
            a, b, c = 1, 2.5, "x"
            for i in range(n):
                a, b, c = c, a, b
                a = b = b
                a, b = b, c
                c = d = a
            return a, b, c, d
        x = f(N)
        y = f(N)
        self.assertEqual(x, y)
        self.assertEqual(f(3), (1, 2.5, 1, 1))

    def test_identity(self):
        a = object()

        def f(x, y):
            r = 0
            for i in range(N):
                if x is y:
                    r = r + 1
                if x is not y:
                    r = r - 1
                if x is None:
                    r = r + 2
                if y is not None:
                    r = r - 2
            return r
        self.assertEqual(f(a, a), -N)
        self.assertEqual(f(None, None), 3 * N)
        self.assertEqual(f(None, a), -N)
        self.assertEqual(f(True, 1), -3 * N)
        self.assertEqual(f("a" * 40, "a" * 41), -3 * N)

    def test_truth(self):
        class B:
            def __init__(self, v):
                self.v = v

            def __bool__(self):
                return self.v

        class L:
            def __len__(self):
                return 0

        def f(x):
            r = 0
            for i in range(N):
                if x:
                    r = r + 1
                if not x:
                    r = r - 1
                y = not x
                if y:
                    r = r - 1
            return r
        for v, t in [(0, 0), (1, 1), (2**80, 1), ("", 0), ("a", 1), ((), 0),
                     ([1], 1), ({}, 0), (set(), 0), (None, 0), (0.0, 0),
                     (B(True), 1), (B(False), 0), (L(), 0), (object(), 1),
                     (b"", 0), (range(0), 0), (range(3), 1)]:
            with self.subTest(v=repr(v)[:30]):
                self.assertEqual(f(v), N if t else -2 * N)

    def test_cells(self):
        def f(n):
            t = 0

            def g():
                return t
            for i in range(n):
                t = t + i
            return g(), t
        s = N * (N - 1) // 2
        self.assertEqual(f(N), (s, s))

        def h(n):
            def g(k):
                r = 0
                for i in range(k):
                    if n is not None:
                        r = r + 1
                return r
            return g(n)
        self.assertEqual(h(N), N)


class Loops(unittest.TestCase):
    def test_iterables(self):
        def f(xs):
            last = None
            n = 0
            for x in xs:
                last = x
                n = n + 1
            return n, last
        self.assertEqual(f(range(N)), (N, N - 1))
        self.assertEqual(f(range(N, 0, -3))[1], N % 3 or 3)
        self.assertEqual(f(range(2**63 - 5, 2**63 + 5)), (10, 2**63 + 4))
        self.assertEqual(f(list(range(N))), (N, N - 1))
        self.assertEqual(f(tuple("ab" * N)), (2 * N, "b"))
        self.assertEqual(f("ab" * N), (2 * N, "b"))
        self.assertEqual(f({i: i for i in range(N)}), (N, N - 1))
        self.assertEqual(f(iter([])), (0, None))
        self.assertEqual(f(x for x in range(N)), (N, N - 1))

    def test_list_changes_under_loop(self):
        def f(xs, n):
            t = 0
            for x in xs:
                t = t + 1
                if t < n:
                    xs.append(x)
            return t
        self.assertEqual(f([1] * 50, N), N + 49)

        def g(xs):
            t = 0
            for x in xs:
                t = t + 1
                if x == 100:
                    xs.clear()
            return t
        self.assertEqual(g(list(range(N))), 101)

    def test_nested_break_continue(self):
        def f(n):
            t = 0
            i = 0
            while True:
                i = i + 1
                if i > n:
                    break
                if i % 3 == 0:
                    continue
                for j in range(5):
                    if j == 3:
                        break
                    t = t + j
                else:
                    t = t + 1000
            return t
        self.assertEqual(f(N), 3 * (N - N // 3))

    def test_append(self):
        def f(n):
            return [i for i in range(n)], [i * 2 for i in range(n) if i & 1]
        a, b = f(N)
        self.assertEqual(a, list(range(N)))
        self.assertEqual(b, list(range(2, 2 * N, 4)))

    def test_subscripts(self):
        def f(xs, i):
            r = None
            for _ in range(N):
                r = xs[i]
            return r
        self.assertEqual(f([1, 2, 3], -1), 3)
        self.assertEqual(f((1, 2, 3), 0), 1)
        self.assertEqual(f([1, 2, 3], True), 2)
        self.assertEqual(f({2**80: 4}, 2**80), 4)
        self.assertEqual(f("abc", 1), "b")
        self.assertEqual(f(b"abc", 1), 98)
        for xs, i, e in [([1], 1, IndexError), ((1,), -2, IndexError),
                         ([1], 2**70, IndexError), ({}, 1, KeyError),
                         ([1], 1.0, TypeError)]:
            with self.assertRaises(e):
                f(xs, i)


class Attributes(unittest.TestCase):
    def read(self, o, n=N):
        r = None
        for i in range(n):
            r = o.a
        return r

    def write(self, o, v, n=N):
        for i in range(n):
            o.a = v

    def test_read_and_store(self):
        for cls in Slots, Plain:
            with self.subTest(cls=cls.__name__):
                o = cls(1, "b")
                self.assertEqual(self.read(o), 1)
                self.write(o, [2])
                self.assertEqual(self.read(o), [2])
                del o.a
                with self.assertRaises(AttributeError):
                    self.read(o)
                self.write(o, 3, 1)
                self.assertEqual(self.read(o), 3)

    def test_class_changes(self):
        class C:
            def __init__(self):
                self.a = 1
        o = C()
        self.assertEqual(self.read(o), 1)
        C.a = property(lambda s: "prop", lambda s, v: s.__dict__.update(z=v))
        self.assertEqual(self.read(o), "prop")
        self.write(o, 5)
        self.assertEqual(o.__dict__, {"a": 1, "z": 5})
        del C.a
        self.assertEqual(self.read(o), 1)

        class D:
            __slots__ = ("x", "a")
        d = D()
        d.a = "d"
        self.assertEqual(self.read(d), "d")
        self.assertEqual(self.read(o), 1)

    def test_setattr_hook(self):
        class C:
            def __init__(self):
                self.a = 0
        o = C()
        self.write(o, 1)
        log = []
        C.__setattr__ = lambda s, k, v: log.append((k, v))
        self.write(o, 2, 3)
        self.assertEqual(log, [("a", 2)] * 3)
        self.assertEqual(o.a, 1)

    def test_replaced_dict(self):
        o = Plain(1, 2)
        self.assertEqual(self.read(o), 1)
        o.__dict__ = {"b": 5, "a": 9}
        self.assertEqual(self.read(o), 9)
        self.write(o, 10)
        self.assertEqual(o.__dict__, {"b": 5, "a": 10})

    def test_old_value_dies(self):
        log = []

        class T:
            def __del__(self):
                log.append("del")
        for cls in Slots, Plain:
            o = cls(0, 0)
            self.write(o, 1)
            o.a = T()
            log.clear()
            self.write(o, 2, 1)
            self.assertEqual(log, ["del"])


class Globals(unittest.TestCase):
    def test_changes(self):
        ns = {"x": 1}
        exec("def f(n):\n    r = 0\n    for i in range(n):\n        r = r + x\n"
             "    return r\n", ns)
        self.assertEqual(ns["f"](N), N)
        ns["x"] = 2
        self.assertEqual(ns["f"](N), 2 * N)
        ns["x"] = 0.5
        self.assertEqual(ns["f"](N), N / 2)
        del ns["x"]
        with self.assertRaises(NameError):
            ns["f"](N)
        ns["__builtins__"]["x"] = 3
        try:
            self.assertEqual(ns["f"](N), 3 * N)
        finally:
            del ns["__builtins__"]["x"]


class Interruptions(unittest.TestCase):
    def test_threads_take_turns(self):
        # A loop of simple instructions lets another thread run.
        stop = [False]
        seen = []

        def spin():
            n = 0
            while not stop[0]:
                n = n + 1
            seen.append(n)
        t = threading.Thread(target=spin)
        t.start()
        deadline = time.monotonic() + 30
        k = 0
        while k < 200000 and time.monotonic() < deadline:
            k = k + 1
        stop[0] = True
        t.join(30)
        self.assertFalse(t.is_alive())
        self.assertEqual(k, 200000)
        self.assertEqual(len(seen), 1)

    @unittest.skipUnless(hasattr(signal, "setitimer"), "needs setitimer")
    def test_signal_stops_a_loop(self):
        class Stop(Exception):
            pass

        def handler(*a):
            raise Stop
        old = signal.signal(signal.SIGALRM, handler)
        try:
            signal.setitimer(signal.ITIMER_REAL, 0.05)
            with self.assertRaises(Stop):
                n = 0
                while True:
                    n = n + 1
        finally:
            signal.setitimer(signal.ITIMER_REAL, 0)
            signal.signal(signal.SIGALRM, old)

    def test_traceback_line(self):
        def f(n, d):
            t = 0
            for i in range(n):
                t = t + 1
                t = t + 1 // d[i]
            return t
        d = [1] * N
        self.assertEqual(f(N, d), 2 * N)
        d[N // 2] = 0
        try:
            f(N, d)
        except ZeroDivisionError as e:
            tb = e.__traceback__.tb_next
            self.assertEqual(tb.tb_lineno - f.__code__.co_firstlineno, 4)
            self.assertEqual(tb.tb_frame.f_locals["i"], N // 2)
            self.assertEqual(tb.tb_frame.f_locals["t"], N + 1)
        else:
            self.fail("no error")

    def test_frames_seen_mid_loop(self):
        def look():
            f = sys._getframe(1)
            return f.f_lineno - f.f_code.co_firstlineno, f.f_locals["i"]

        def f(n):
            r = set()
            for i in range(n):
                a = i
                b = a
                r.add(look())
            return r
        self.assertEqual(f(N), {(5, i) for i in range(N)})

    def test_trace_turned_on_mid_loop(self):
        lines = []

        def tracer(frame, event, arg):
            if frame.f_code.co_name == "f" and event == "line":
                lines.append(frame.f_lineno - frame.f_code.co_firstlineno)
            return tracer

        def f(n):
            t = 0
            for i in range(n):
                if i == n - 2:
                    sys._getframe().f_trace = tracer
                    sys.settrace(tracer)
                t = t + 1
            sys.settrace(None)
            return t
        old = sys.gettrace()
        try:
            self.assertEqual(f(N), N)
        finally:
            sys.settrace(old)
        self.assertEqual(lines, [6, 2, 3, 6, 2, 7])

    def test_generators(self):
        def g(n):
            t = 0
            for i in range(n):
                t = t + i
                a, b = t, i
                if b is not None:
                    yield a
        s = list(g(N))
        self.assertEqual(s[-1], N * (N - 1) // 2)
        self.assertEqual(len(s), N)
        x = g(N)
        next(x)
        x.close()
        self.assertEqual(list(x), [])

    def test_collected_in_a_loop(self):
        class C:
            pass

        def f(n):
            r = []
            for i in range(n):
                c = C()
                c.me = c
                r.append(weakref.ref(c))
                c = i
            return r
        r = f(N)
        gc.collect()
        self.assertEqual([x for x in r if x() is not None], [])


if __name__ == "__main__":
    unittest.main()
