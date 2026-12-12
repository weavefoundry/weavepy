"""Decorator wrappers that only forward their arguments, as callbacks.

A wrapper whose whole body is `return fn(*args, **kwargs)` (or `return
fn(*a)`), with `fn` its one free variable, called by `map`, `filter`,
`sorted` or `sum` runs its target directly when the target's call runs no
code, with no frame for the wrapper. What the full call gives must not
change: an error from the target is raised through the wrapper (its frame
in the traceback), the cell's current value is the one called, an empty
cell raises `NameError`, a wrapper that names itself recurses until
`RecursionError`, and trace hooks see both frames.
"""

import functools
import sys
import traceback
import unittest

ROUNDS = 3000


def deco(fn):
    @functools.wraps(fn)
    def wrapper(*args, **kwargs):
        return fn(*args, **kwargs)

    return wrapper


def deco_pos(fn):
    def wrapper(*a):
        return fn(*a)

    return wrapper


@deco
def inc(a):
    return a + 1


@deco
def add(a, b):
    return a + b


@deco_pos
def neg(a):
    return -a


@deco
def positive(a):
    return a > 0


def warm(fn, *args):
    for _ in range(ROUNDS):
        fn(*args)
        list(map(fn, *([x] for x in args)))


class ForwardingWrapperTests(unittest.TestCase):
    def setUp(self):
        warm(inc, 1)
        warm(add, 1, 2)
        warm(neg, 1)
        warm(positive, 1)

    def test_map_filter_sorted_sum(self):
        xs = list(range(-5, 20))
        for _ in range(50):
            self.assertEqual(list(map(inc, xs)), [x + 1 for x in xs])
            self.assertEqual(list(map(add, xs, xs)), [2 * x for x in xs])
            self.assertEqual(list(map(neg, xs)), [-x for x in xs])
            self.assertEqual(list(filter(positive, xs)), [x for x in xs if x > 0])
            self.assertEqual(sorted(xs, key=neg), sorted(xs, reverse=True))
            self.assertEqual(sum(map(add, xs, xs)), 2 * sum(xs))
            self.assertEqual(max(xs, key=neg), -5)
            out = []
            for v in map(inc, xs):
                out.append(v)
            self.assertEqual(out, [x + 1 for x in xs])

    def test_declined_items(self):
        class Num:
            def __init__(self, v):
                self.v = v

            def __add__(self, other):
                return Num(self.v + other)

            def __eq__(self, other):
                return isinstance(other, Num) and self.v == other.v

        for _ in range(50):
            self.assertEqual(list(map(inc, [1, 2.5, 2**80])), [2, 3.5, 2**80 + 1])
            self.assertEqual(list(map(inc, [Num(1)])), [Num(2)])

    def test_error_names_the_wrapper(self):
        for _ in range(20):
            try:
                list(map(inc, [1, "x"]))
            except TypeError as e:
                names = [f.name for f in traceback.extract_tb(e.__traceback__)]
            else:
                self.fail("no TypeError")
            self.assertEqual(names[-2:], ["wrapper", "inc"])

    def test_cell_rebound(self):
        def make():
            def first(a):
                return a + 1

            def second(a):
                return a * 10

            target = first

            def wrapper(*args, **kwargs):
                return target(*args, **kwargs)

            def switch():
                nonlocal target
                target = second

            return wrapper, switch, first

        w, switch, first = make()
        warm(first, 1)
        for _ in range(ROUNDS):
            list(map(w, [1, 2]))
        self.assertEqual(list(map(w, [1, 2])), [2, 3])
        switch()
        self.assertEqual(list(map(w, [1, 2])), [10, 20])

    def test_empty_cell(self):
        def make():
            def wrapper(*args):
                return target(*args)

            if False:
                target = None
            return wrapper

        w = make()
        with self.assertRaises(NameError):
            list(map(w, [1]))

    def test_self_reference(self):
        def make():
            def w(*a):
                return w(*a)

            return w

        w = make()
        with self.assertRaises(RecursionError):
            list(map(w, [1]))

    def test_targets(self):
        wl = deco(len)
        wm = deco([10, 20, 30].index)
        wt = deco(int)
        ws = deco(str.upper)
        for _ in range(ROUNDS):
            list(map(wl, ["ab"]))
            list(map(wt, ["5"]))
        self.assertEqual(list(map(wl, ["", "ab", (1, 2, 3)])), [0, 2, 3])
        self.assertEqual(list(map(wm, [20, 30])), [1, 2])
        self.assertEqual(list(map(wt, ["5", 2.5])), [5, 2])
        self.assertEqual(list(map(ws, ["a", "b"])), ["A", "B"])
        with self.assertRaises(ValueError):
            list(map(wm, [99]))
        with self.assertRaises(ValueError):
            list(map(wt, ["x"]))

    def test_code_replaced(self):
        w = deco(lambda a: a + 1)
        for _ in range(ROUNDS):
            list(map(w, [1]))

        self.assertEqual(list(map(w, [1, 2])), [2, 3])

        def deco2(fn):
            def wrapper(*args, **kwargs):
                return ("other", fn(*args, **kwargs))

            return wrapper

        w.__code__ = deco2(None).__code__
        self.assertEqual(list(map(w, [1, 2])), [("other", 2), ("other", 3)])
        w.__code__ = deco(None).__code__
        self.assertEqual(list(map(w, [1, 2])), [2, 3])

        w2 = deco(abs)
        for _ in range(ROUNDS):
            list(map(w2, [-1]))
        self.assertEqual(list(map(w2, [-3])), [3])

    def test_direct_calls(self):
        # The same wrappers called from Python code.
        total = 0
        for i in range(ROUNDS):
            total += add(i, 1) + inc(i) + neg(i)
        self.assertEqual(total, sum(range(ROUNDS)) + 2 * ROUNDS)
        for _ in range(20):
            self.assertEqual(add(2.5, 1), 3.5)
            self.assertEqual(add("a", "b"), "ab")
            try:
                add(1, "x")
            except TypeError as e:
                names = [f.name for f in traceback.extract_tb(e.__traceback__)]
            else:
                self.fail("no TypeError")
            self.assertEqual(names[-2:], ["wrapper", "add"])

    def test_direct_calls_rebound_and_methods(self):
        def make():
            def first(a):
                return a + 1

            def second(a):
                return a * 10

            target = first

            def wrapper(*args):
                return target(*args)

            def switch():
                nonlocal target
                target = second

            return wrapper, switch

        w, switch = make()
        out = [w(i) for i in range(ROUNDS)]
        self.assertEqual(out[-1], ROUNDS)
        switch()
        self.assertEqual([w(i) for i in range(3)], [0, 10, 20])

        class C:
            def __init__(self, v):
                self.v = v

            @deco
            def get(self, k):
                return self.v + k

        c = C(5)
        self.assertEqual(sum(c.get(i) for i in range(ROUNDS)), 5 * ROUNDS + sum(range(ROUNDS)))
        self.assertEqual(C(1).get(2), 3)

        @deco
        def loopy(n):
            t = 0
            for i in range(n):
                t += i
            return t

        self.assertEqual([loopy(4) for _ in range(ROUNDS)][-1], 6)

        @deco
        def kw(a, b=2, *, c=3):
            return a + b + c

        self.assertEqual([kw(i) for i in range(ROUNDS)][-1], ROUNDS - 1 + 5)
        self.assertEqual(kw(1, c=0), 3)
        with self.assertRaises(TypeError):
            kw()

    def test_trace_hook(self):
        calls = []

        def tracer(frame, event, arg):
            if event == "call":
                calls.append(frame.f_code.co_name)
            return None

        sys.settrace(tracer)
        try:
            got = list(map(inc, [1, 2]))
        finally:
            sys.settrace(None)
        self.assertEqual(got, [2, 3])
        self.assertEqual(calls, ["wrapper", "inc", "wrapper", "inc"])

    def test_profile_hook(self):
        calls = []

        def prof(frame, event, arg):
            if event == "call":
                calls.append(frame.f_code.co_name)

        sys.setprofile(prof)
        try:
            got = sorted([3, 1, 2], key=neg)
        finally:
            sys.setprofile(None)
        self.assertEqual(got, [3, 2, 1])
        self.assertEqual(calls.count("wrapper"), 3)
        self.assertEqual(calls.count("neg"), 3)


if __name__ == "__main__":
    unittest.main()
