"""`f(*args)` in compiled code where `f` is a warm leaf the tuple's items
fill exactly: results, bound methods, keyword-only defaults, an empty
`**` mapping, an effect leaf (an attribute store), a raising body,
shapes the lane leaves to the general call (too few items, a list,
keywords, varargs), and a function whose code is replaced."""

import unittest

N = 3000


def add(a, b):
    return a + b


def kwdef(a, b, *, c=10):
    return a + b + c


def withdef(a, b=5):
    return a * b


def div(a, b):
    return a // b


def va(*xs):
    return len(xs)


class Box:
    def __init__(self):
        self.v = 0

    def m(self, a, b):
        return a - b

    def put(self, a, b):
        self.v = a + b


class SpreadLeafTests(unittest.TestCase):
    def test_exact(self):
        args = (3, 4)
        t = 0
        for _ in range(N):
            t += add(*args)
        self.assertEqual(t, 7 * N)
        for _ in range(N):
            self.assertEqual(kwdef(*args), 17)
            self.assertEqual(add(*args, **{}), 7)

    def test_bound_and_effect(self):
        b = Box()
        args = (9, 2)
        for _ in range(N):
            self.assertEqual(b.m(*args), 7)
            b.put(*args)
        self.assertEqual(b.v, 11)

    def test_other_shapes(self):
        for _ in range(N // 10):
            self.assertEqual(withdef(*(3,)), 15)
            self.assertEqual(add(*[1, 2]), 3)
            self.assertEqual(add(*(1,), b=5), 6)
            self.assertEqual(va(*(1, 2, 3)), 3)
            with self.assertRaises(TypeError):
                add(*(1, 2, 3))

    def test_raising(self):
        args = (1, 0)
        for _ in range(N // 10):
            with self.assertRaises(ZeroDivisionError):
                div(*args)

    def test_code_replaced(self):
        def f(a, b):
            return a + b

        def g(a, b):
            return a * b

        args = (3, 4)
        for _ in range(N):
            self.assertEqual(f(*args), 7)
        f.__code__ = g.__code__
        for _ in range(N):
            self.assertEqual(f(*args), 12)

    def test_forwarder(self):
        def deco(fn):
            def w(*a, **k):
                return fn(*a, **k)

            return w

        wadd = deco(add)
        for _ in range(N):
            self.assertEqual(wadd(1, 2), 3)
            self.assertEqual(wadd(1, b=2), 3)


if __name__ == "__main__":
    unittest.main()
