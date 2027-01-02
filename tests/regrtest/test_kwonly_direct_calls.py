"""Calls of functions with keyword-only parameters from compiled code.

Each shape runs often enough that both the caller and the callee compile,
so that the callee is entered straight from the caller's code.
"""

import sys
import unittest

N = 1200


class Token:
    pass


def kwonly(a, *, b=2, c=3):
    x = a
    y = (x, b, c)
    return y


def kwonly_required(a, *, b, c=3):
    y = [a, b, c]
    return y


def mixed(a, b=1, *, c=2, d=3):
    r = (a, b, c, d)
    return r


def with_star(a, *rest, k=5, **kw):
    r = (a, rest, k, kw)
    return r


def unordered(a, *, b, c=3, d=4):
    r = (a, b, c, d)
    return r


def closure_maker(z):
    def inner(a, *, b=2, c=z):
        r = (a, b, c, z)
        return r

    return inner


def cell_maker(a, *, b=2, c=3):
    def get():
        return a, b, c

    return get


class C:
    def __init__(self, a, *, b=2, c=None):
        self.a = a
        self.b = b
        self.c = c
        self.d = [a, b, c]

    def update(self, *, width=1, height=2, extra=None):
        t = (self.a, width, height, extra)
        return t

    @classmethod
    def make(cls, a, *, c=7):
        r = cls(a, c=c)
        return r


class KwonlyCalls(unittest.TestCase):
    def test_defaults(self):
        def run(n):
            out = None
            for i in range(n):
                out = kwonly(i)
                if out != (i, 2, 3):
                    return i, out
            return out

        self.assertEqual(run(N), (N - 1, 2, 3))

    def test_some_named(self):
        def run(n):
            for i in range(n):
                r = kwonly(i, c=i + 1)
                if r != (i, 2, i + 1):
                    return i, r
                r = kwonly(i, c=1, b=i)
                if r != (i, i, 1):
                    return i, r
                r = kwonly(a=i, b="x")
                if r != (i, "x", 3):
                    return i, r
            return None

        self.assertIsNone(run(N))

    def test_required(self):
        def run(n):
            for i in range(n):
                r = kwonly_required(i, b=i)
                if r != [i, i, 3]:
                    return i, r
                r = unordered(i, b=1, d=i)
                if r != (i, 1, 3, i):
                    return i, r
            return None

        self.assertIsNone(run(N))

    def test_required_missing(self):
        def run(n):
            seen = 0
            for i in range(n):
                try:
                    if i % 3:
                        kwonly_required(i, b=1)
                    else:
                        kwonly_required(i)
                except TypeError as e:
                    if "keyword-only argument: 'b'" not in str(e):
                        return str(e)
                    seen += 1
            return seen

        self.assertEqual(run(N), N // 3)

    def test_too_many_positionals(self):
        def run(n):
            seen = 0
            for i in range(n):
                try:
                    if i % 2:
                        kwonly(i)
                    else:
                        kwonly(i, 1)
                except TypeError as e:
                    if "takes 1 positional argument but 2" not in str(e):
                        return str(e)
                    seen += 1
            return seen

        self.assertEqual(run(N), N // 2)

    def test_positional_defaults_too(self):
        def run(n):
            for i in range(n):
                for r, want in (
                    (mixed(i), (i, 1, 2, 3)),
                    (mixed(i, 9), (i, 9, 2, 3)),
                    (mixed(i, d=9), (i, 1, 2, 9)),
                    (mixed(i, c=9, b=8), (i, 8, 9, 3)),
                    (mixed(i, 7, c=9, d=8), (i, 7, 9, 8)),
                ):
                    if r != want:
                        return i, r, want
            return None

        self.assertIsNone(run(N))

    def test_with_star(self):
        def run(n):
            for i in range(n):
                for r, want in (
                    (with_star(i), (i, (), 5, {})),
                    (with_star(i, 1, 2), (i, (1, 2), 5, {})),
                    (with_star(i, 1, k=2), (i, (1,), 2, {})),
                    (with_star(i, z=1), (i, (), 5, {"z": 1})),
                    (with_star(i, 3, z=1, k=2, y=i), (i, (3,), 2, {"z": 1, "y": i})),
                ):
                    if r != want:
                        return i, r, want
            return None

        self.assertIsNone(run(N))

    def test_closures(self):
        inner = closure_maker(11)

        def run(n):
            for i in range(n):
                if inner(i) != (i, 2, 11, 11):
                    return i
                if inner(i, b=i) != (i, i, 11, 11):
                    return i
                if cell_maker(i)() != (i, 2, 3):
                    return i
                if cell_maker(i, c=i)() != (i, 2, i):
                    return i
            return None

        self.assertIsNone(run(N))

    def test_methods_and_constructors(self):
        def run(n):
            for i in range(n):
                c = C(i)
                if c.d != [i, 2, None]:
                    return i, c.d
                c = C(i, c=i)
                if c.d != [i, 2, i]:
                    return i, c.d
                if c.update() != (i, 1, 2, None):
                    return i
                if c.update(height=i) != (i, 1, i, None):
                    return i
                if c.update(extra=c, width=3)[3] is not c:
                    return i
                if C.make(i).d != [i, 2, 7]:
                    return i
                if C.make(i, c=1).d != [i, 2, 1]:
                    return i
            return None

        self.assertIsNone(run(N))

    def test_fresh_functions(self):
        def run(n):
            for i in range(n):
                def f(a, *, b=i, c=3):
                    r = (a, b, c)
                    return r

                if f(1) != (1, i, 3) or f(1, c=2) != (1, i, 2):
                    return i
            return None

        self.assertIsNone(run(N))

    def test_replaced_defaults(self):
        def f(a, *, b=2, c=3):
            r = (a, b, c)
            return r

        def run(n):
            out = []
            for i in range(n):
                out.append(f(i))
                out.append(f(i, b=0))
            return out

        self.assertEqual(run(N)[-2:], [(N - 1, 2, 3), (N - 1, 0, 3)])
        f.__kwdefaults__ = {"c": 30, "b": 20}
        self.assertEqual(run(N)[-2:], [(N - 1, 20, 30), (N - 1, 0, 30)])
        f.__kwdefaults__ = {"c": 30}
        with self.assertRaises(TypeError):
            run(1)
        f.__kwdefaults__ = None
        with self.assertRaises(TypeError):
            run(1)

    def test_replaced_code(self):
        def f(a, *, b=2, c=3):
            r = (a, b, c)
            return r

        def g(a, *, c=5, b=6):
            r = ("g", a, b, c)
            return r

        def run(n):
            out = []
            for i in range(n):
                out.append(f(i))
            return out[-1]

        self.assertEqual(run(N), (N - 1, 2, 3))
        f.__code__ = g.__code__
        self.assertEqual(run(N), ("g", N - 1, 2, 3))

    @unittest.skipUnless(hasattr(sys, "getrefcount"), "needs getrefcount")
    def test_references(self):
        tok = Token()

        def f(a, *, b=tok, c=3):
            r = [a, b, c]
            return r

        def run(n):
            for i in range(n):
                f(i)
                f(i, c=tok)
                f(tok, b=i)
            return None

        run(3)
        before = sys.getrefcount(tok)
        run(N)
        self.assertEqual(sys.getrefcount(tok), before)

    def test_recursion(self):
        def down(n, *, acc=0):
            m = n - 1
            if n == 0:
                return acc
            return down(m, acc=acc + n)

        def run(n):
            for _ in range(n):
                r = down(20)
            return r

        self.assertEqual(run(100), 210)
        with self.assertRaises(RecursionError):
            down(10 ** 6)


if __name__ == "__main__":
    unittest.main()
