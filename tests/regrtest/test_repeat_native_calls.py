"""Calls of a small looping function from a loop, over and over.

The compiled caller keeps the callee's activation ready between two calls of
the same function. Each test changes something the kept activation relies on
in the middle of the loop, or has the callee leave compiled code.
"""

import gc
import sys
import unittest
import weakref

N = 3000


def total(n):
    s = 0
    for i in range(n):
        s += i * i
    return s


def scaled(x, n):
    s = 0.0
    for i in range(n):
        s += x * i
    return s


def summed(xs):
    s = 0
    for i in range(len(xs)):
        s += xs[i]
    return s


def grow(n):
    xs = list(range(n))
    s = 0
    for i in range(n):
        s += xs[i]
        xs[i] = s
    return s


class Meter:
    def __init__(self, k):
        self.k = k
        self.seen = 0

    def run(self, n):
        s = 0
        for i in range(n):
            s += self.k
        return s

    def count(self, n):
        for i in range(n):
            self.seen += 1

    def me(self, n):
        for i in range(n):
            self.seen += 1
        return self


class Special(Meter):
    def run(self, n):
        s = 0
        for i in range(n):
            s -= self.k
        return s


class Values(unittest.TestCase):
    def test_one_callee(self):
        def loop(n):
            t = 0
            for i in range(n):
                t += total(4)
            return t
        self.assertEqual(loop(N), 14 * N)

    def test_arguments_change(self):
        def loop(n):
            t = 0
            for i in range(n):
                t += total(i % 7)
            return t
        want = sum(sum(j * j for j in range(i % 7)) for i in range(N))
        self.assertEqual(loop(N), want)

    def test_callees_in_turn(self):
        def loop(n):
            t = 0
            f = 0.0
            for i in range(n):
                t += total(3)
                f += scaled(0.5, 3)
                t += grow(4)
            return t, f
        self.assertEqual(loop(N), ((5 + 6) * N, 1.5 * N))

    def test_nested(self):
        def middle(n):
            s = 0
            for i in range(n):
                s += total(3) + grow(3)
            return s

        def loop(n):
            t = 0
            for i in range(n):
                t += middle(2)
            return t
        self.assertEqual(loop(N), 2 * (5 + 3) * N)

    def test_lists(self):
        def loop(xs, ys, n):
            t = 0
            for i in range(n):
                t += summed(xs) - summed(ys)
            return t
        self.assertEqual(loop([1, 2, 3], [1, 1], N), 4 * N)

    def test_locals_start_unassigned(self):
        def last(n):
            for i in range(n):
                k = i
            return k

        def loop(n):
            t = 0
            for i in range(n):
                t += last(3)
            return t
        self.assertEqual(loop(N), 2 * N)
        with self.assertRaises(UnboundLocalError):
            last(0)

        def loop_then_none(n):
            t = 0
            for i in range(n):
                t += last(3 if i < n - 1 else 0)
            return t
        with self.assertRaises(UnboundLocalError):
            loop_then_none(N)


class Methods(unittest.TestCase):
    def test_method(self):
        def loop(m, n):
            t = 0
            for i in range(n):
                t += m.run(4)
                m.count(2)
            return t
        m = Meter(3)
        self.assertEqual(loop(m, N), 12 * N)
        self.assertEqual(m.seen, 2 * N)

    def test_receivers_change(self):
        def loop(ms, n):
            t = 0
            for i in range(n):
                t += ms[i % len(ms)].run(3)
            return t
        self.assertEqual(loop([Meter(1), Meter(2)], N), 9 * (N // 2))
        self.assertEqual(loop([Meter(1), Special(1)], N), 0)

    def test_returns_self(self):
        def loop(m, n):
            same = 0
            for i in range(n):
                if m.me(2) is m:
                    same += 1
            return same
        m = Meter(1)
        self.assertEqual(loop(m, N), N)
        self.assertEqual(m.seen, 2 * N)
        r = weakref.ref(m)
        del m
        gc.collect()
        self.assertIsNone(r())

    def test_method_replaced(self):
        class M(Meter):
            def run(self, n):
                s = 0
                for i in range(n):
                    s += 1
                return s

        def other(self, n):
            return 100

        def loop(m, n):
            t = 0
            for i in range(n):
                if i == n - 10:
                    M.run = other
                t += m.run(4)
            return t
        self.assertEqual(loop(M(1), N), 4 * (N - 10) + 1000)


class Leaving(unittest.TestCase):
    def test_overflow(self):
        def loop(n):
            t = 0
            for i in range(n):
                t += power(2 if i % 1000 else 1 << 40)
            return t

        def power(b):
            r = 1
            for i in range(3):
                r *= b
            return r
        want = 8 * (N - N // 1000) + (N // 1000) * (1 << 120)
        self.assertEqual(loop(N), want)

    def test_raises(self):
        def at(xs, n):
            s = 0
            for i in range(n):
                s += xs[i]
            return s

        def loop(xs, n):
            t = bad = 0
            for i in range(n):
                try:
                    t += at(xs, 3 if i % 100 else 4)
                except IndexError:
                    bad += 1
            return t, bad
        self.assertEqual(loop([1, 2, 3], N),
                         (6 * (N - N // 100), N // 100))

    def test_traceback(self):
        def div(a, n):
            s = 0
            for i in range(n):
                s += 10 // (a - i)
            return s

        def loop(n):
            t = 0
            for i in range(n):
                t += div(5 if i < n - 1 else 2, 4)
            return t
        try:
            loop(N)
        except ZeroDivisionError as e:
            tb = e.__traceback__
            names = []
            while tb is not None:
                names.append(tb.tb_frame.f_code.co_name)
                last = tb.tb_frame.f_locals
                tb = tb.tb_next
            self.assertEqual(names, ["test_traceback", "loop", "div"])
            self.assertEqual((last["a"], last["n"], last["i"]), (2, 4, 2))
        else:
            self.fail("nothing raised")

    def test_result_type_changes(self):
        def pick(k, n):
            s = 0
            for i in range(n):
                s += i
            if k:
                return s
            return "x" * s

        def loop(n):
            got = {}
            for i in range(n):
                v = pick(i % 50, 3)
                got[v] = got.get(v, 0) + 1
            return got
        self.assertEqual(loop(N), {3: N - N // 50, "xxx": N // 50})

    def test_recursion(self):
        def down(n):
            s = 0
            for i in range(2):
                s += n
            if n:
                return s + down(n - 1)
            return s

        def loop(n):
            t = 0
            for i in range(n):
                t += down(5)
            return t
        self.assertEqual(loop(N), 30 * N)

    def test_recursion_limit(self):
        def forever(n):
            s = 0
            for i in range(2):
                s += i
            return s + forever(n + 1)

        def loop(n):
            hits = 0
            for i in range(n):
                try:
                    forever(0)
                except RecursionError:
                    hits += 1
            return hits
        self.assertEqual(loop(20), 20)
        self.assertEqual(total(4), 14)


STEP = 1


def stepped(n):
    s = 0
    for i in range(n):
        s += STEP
    return s


class Rebinding(unittest.TestCase):
    def test_global_changes(self):
        global STEP

        def loop(n):
            global STEP
            t = 0
            for i in range(n):
                if i == n // 2:
                    STEP = 5
                t += stepped(3)
            return t
        STEP = 1
        try:
            self.assertEqual(loop(N), 3 * (N // 2) + 15 * (N // 2))
        finally:
            STEP = 1

    def test_function_replaced(self):
        ns = {}
        exec("def f(n):\n"
             "    s = 0\n"
             "    for i in range(n): s += 1\n"
             "    return s\n"
             "def g(n):\n"
             "    s = 0\n"
             "    for i in range(n): s += 2\n"
             "    return s\n"
             "def loop(n, how):\n"
             "    global f\n"
             "    t = 0\n"
             "    for i in range(n):\n"
             "        if i == n - 100:\n"
             "            if how: f = g\n"
             "            else: f.__code__ = g.__code__\n"
             "        t += f(4)\n"
             "    return t\n", ns)
        f = ns["f"]
        self.assertEqual(ns["loop"](N, True), 4 * (N - 100) + 800)
        ns["f"] = f
        self.assertEqual(ns["loop"](N, False), 4 * (N - 100) + 800)

    def test_defaults_replaced(self):
        def f(n, k=1):
            s = 0
            for i in range(n):
                s += k
            return s

        def loop(n):
            t = 0
            for i in range(n):
                if i == n - 100:
                    f.__defaults__ = (3,)
                t += f(2)
            return t
        self.assertEqual(loop(N), 2 * (N - 100) + 600)

    def test_builtin_shadowed(self):
        ns = {}
        exec("def f(n):\n"
             "    s = 0\n"
             "    for i in range(n): s += abs(-1)\n"
             "    return s\n"
             "def loop(n):\n"
             "    global abs\n"
             "    t = 0\n"
             "    for i in range(n):\n"
             "        if i == n - 100: abs = lambda x: 7\n"
             "        t += f(2)\n"
             "    return t\n", ns)
        self.assertEqual(ns["loop"](N), 2 * (N - 100) + 1400)


class Observing(unittest.TestCase):
    def test_trace_installed(self):
        seen = []

        def trace(frame, event, arg):
            if frame.f_code is total.__code__ and event == "call":
                seen.append(frame.f_locals["n"])
            return None

        def loop(n):
            t = 0
            for i in range(n):
                if i == n - 5:
                    sys.settrace(trace)
                t += total(4)
            return t
        old = sys.gettrace()
        try:
            self.assertEqual(loop(N), 14 * N)
        finally:
            sys.settrace(old)
        self.assertEqual(seen, [4] * 5)

    def test_objects_die_in_time(self):
        class Node:
            def __init__(self, v):
                self.v = v

            def __del__(self):
                gone.append(self.v)

        def use(node, n):
            s = 0
            for i in range(n):
                s += node.v
            return s

        def loop(n):
            t = 0
            late = 0
            for i in range(n):
                t += use(Node(1), 3)
                if len(gone) != i + 1:
                    late += 1
            return t, late
        gone = []
        self.assertEqual(loop(N), (3 * N, 0))

    def test_weakrefs_clear(self):
        class Node:
            pass

        def hold(node, n):
            s = 0
            for i in range(n):
                s += 1
            return s

        def loop(n):
            live = 0
            for i in range(n):
                node = Node()
                r = weakref.ref(node)
                hold(node, 3)
                del node
                if r() is not None:
                    live += 1
            return live
        self.assertEqual(loop(N), 0)


if __name__ == "__main__":
    unittest.main()
