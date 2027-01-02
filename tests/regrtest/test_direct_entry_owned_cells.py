"""Hot calls of functions whose code has cell variables of its own.

A function that defines a closure over its own parameters or locals
(def outer(x): def inner(): return x) makes fresh cells on every call.
These tests call such functions from hot loops in compiled code and pin
the cells' values, their independence across calls, the closures that
outlive the call, and the frames and errors seen from inside.
"""

import sys
import unittest

N = 400


def make_adder(x):
    def add(y):
        return x + y

    return add


def make_unused(x):
    def inner():
        return x

    return 1


def counter(start):
    n = start

    def bump():
        nonlocal n
        n += 1
        return n

    bump()
    bump()
    return n


def cell_not_param(a):
    total = a * 2

    def get():
        return total

    return get() + 1


def with_default(x, k=10):
    def f():
        return x + k

    return f()


def deleted_cell(x):
    def f():
        return x

    first = f()
    del x
    try:
        f()
    except NameError as e:
        return first, type(e).__name__
    return first, None


def raising(x):
    def f():
        return x

    if x % 3 == 0:
        raise ValueError(f())
    return f()


def frame_view(x):
    def f():
        return x

    fr = sys._getframe()
    return fr.f_locals["x"], f()


def recursive(n):
    def f():
        return n

    if n == 0:
        return [f()]
    return recursive(n - 1) + [f()]


class Box:
    def __init__(self, v):
        def get():
            return v

        self.get = get


def outer_closure():
    k = 5

    def mid(x):
        def inner():
            return x + k

        return inner()

    return mid


class OwnedCellsTests(unittest.TestCase):
    def test_closures_keep_their_values(self):
        adders = []
        for i in range(N):
            adders.append(make_adder(i))
        self.assertEqual([a(1) for a in adders[:5]], [1, 2, 3, 4, 5])
        self.assertEqual(adders[-1](0), N - 1)
        self.assertIsNot(adders[0].__closure__[0], adders[1].__closure__[0])

    def test_closure_dropped(self):
        out = 0
        for i in range(N):
            out += make_unused(i)
        self.assertEqual(out, N)

    def test_nonlocal_writes(self):
        out = [counter(i) for i in range(N)]
        self.assertEqual(out[:3], [2, 3, 4])
        self.assertEqual(out[-1], N + 1)

    def test_cell_not_a_parameter(self):
        out = 0
        for i in range(N):
            out += cell_not_param(i)
        self.assertEqual(out, sum(2 * i + 1 for i in range(N)))

    def test_defaults(self):
        out = [with_default(i) for i in range(N)]
        self.assertEqual(out[:2], [10, 11])
        self.assertEqual([with_default(i, 1) for i in range(3)], [1, 2, 3])

    def test_deleted_cell(self):
        for i in range(N):
            self.assertEqual(deleted_cell(i), (i, "NameError"))

    def test_raises(self):
        caught = 0
        total = 0
        for i in range(N):
            try:
                total += raising(i)
            except ValueError as e:
                caught += 1
                self.assertEqual(e.args, (i,))
        self.assertEqual(caught, len(range(0, N, 3)))
        self.assertEqual(total, sum(i for i in range(N) if i % 3))

    def test_frame_locals(self):
        for i in range(N):
            self.assertEqual(frame_view(i), (i, i))

    def test_recursion(self):
        for _ in range(N // 10):
            self.assertEqual(recursive(5), [0, 1, 2, 3, 4, 5])

    def test_constructor(self):
        boxes = [Box(i) for i in range(N)]
        self.assertEqual([b.get() for b in boxes[:3]], [0, 1, 2])
        self.assertEqual(boxes[-1].get(), N - 1)

    def test_cells_and_free_variables(self):
        mid = outer_closure()
        out = [mid(i) for i in range(N)]
        self.assertEqual(out[:3], [5, 6, 7])

    def test_methods(self):
        class C:
            def m(self, x):
                def f():
                    return (self, x)

                return f()

        c = C()
        for i in range(N):
            self.assertEqual(c.m(i), (c, i))


if __name__ == "__main__":
    unittest.main()
