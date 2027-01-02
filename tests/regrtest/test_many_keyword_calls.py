"""Calls naming more than eight keywords bind as the generic binder does.

A call site's keyword permutation holds up to twelve keywords; these
calls run often enough for every tier to take them, in every shape
that permutation serves, and check each result against the arguments
given, with the binding errors raised after the site settled.
"""

import dataclasses
import unittest

N = 300


def f12(a=0, b=0, c=0, d=0, e=0, f=0, g=0, h=0, i=0, j=0, k=0, l=0):
    return (a, b, c, d, e, f, g, h, i, j, k, l)


def f13(a=0, b=0, c=0, d=0, e=0, f=0, g=0, h=0, i=0, j=0, k=0, l=0, m=0):
    return (a, b, c, d, e, f, g, h, i, j, k, l, m)


def kwonly(x, *, a, b, c, d, e, f, g, h, i, j=10):
    return (x, a, b, c, d, e, f, g, h, i, j)


def collect(a, b=0, **rest):
    return a, b, sorted(rest.items())


def star(*args, a=0, b=0, c=0, d=0, e=0, f=0, g=0, h=0, i=0):
    return args, (a, b, c, d, e, f, g, h, i)


def with_cell(a=0, b=0, c=0, d=0, e=0, f=0, g=0, h=0, i=0):
    def inner():
        return a + b + c + d + e + f + g + h + i

    return inner()


@dataclasses.dataclass
class Ten:
    a: int = 0
    b: int = 0
    c: int = 0
    d: int = 0
    e: int = 0
    f: int = 0
    g: int = 0
    h: int = 0
    i: int = 0
    j: int = 0


class Base:
    def __init__(self, option_strings, dest, nargs=None, const=None,
                 default=None, type=None, choices=None, required=False,
                 help=None, metavar=None, deprecated=False):
        self.args = (option_strings, dest, nargs, const, default, type,
                     choices, required, help, metavar, deprecated)


class Derived(Base):
    def __init__(self, option_strings, dest, nargs=None, const=None,
                 default=None, type=None, choices=None, required=False,
                 help=None, metavar=None, deprecated=False):
        super().__init__(
            option_strings=option_strings, dest=dest, nargs=nargs,
            const=const, default=default, type=type, choices=choices,
            required=required, help=help, metavar=metavar,
            deprecated=deprecated)


class Meth:
    def m(self, a=0, b=0, c=0, d=0, e=0, f=0, g=0, h=0, i=0, j=0):
        return (self.__class__.__name__, a, b, c, d, e, f, g, h, i, j)


class ManyKeywordCalls(unittest.TestCase):
    def test_in_order_and_permuted(self):
        for n in range(N):
            self.assertEqual(
                f12(a=n, b=1, c=2, d=3, e=4, f=5, g=6, h=7, i=8, j=9),
                (n, 1, 2, 3, 4, 5, 6, 7, 8, 9, 0, 0))
            self.assertEqual(
                f12(l=n, k=1, j=2, i=3, h=4, g=5, f=6, e=7, d=8, c=9, b=10,
                    a=11),
                (11, 10, 9, 8, 7, 6, 5, 4, 3, 2, 1, n))
            self.assertEqual(
                f12(n, 1, c=2, d=3, e=4, f=5, g=6, h=7, i=8, j=9, k=10),
                (n, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 0))

    def test_thirteen_keywords(self):
        for n in range(N):
            self.assertEqual(
                f13(a=n, b=1, c=2, d=3, e=4, f=5, g=6, h=7, i=8, j=9, k=10,
                    l=11, m=12),
                (n, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12))

    def test_keyword_only(self):
        for n in range(N):
            self.assertEqual(
                kwonly(n, i=9, h=8, g=7, f=6, e=5, d=4, c=3, b=2, a=1),
                (n, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10))

    def test_varkeywords(self):
        for n in range(N):
            self.assertEqual(
                collect(a=n, z=1, y=2, x=3, w=4, v=5, u=6, t=7, s=8, b=9),
                (n, 9, [("s", 8), ("t", 7), ("u", 6), ("v", 5), ("w", 4),
                        ("x", 3), ("y", 2), ("z", 1)]))

    def test_varargs(self):
        for n in range(N):
            self.assertEqual(
                star(n, n + 1, i=9, h=8, g=7, f=6, e=5, d=4, c=3, b=2, a=1),
                ((n, n + 1), (1, 2, 3, 4, 5, 6, 7, 8, 9)))

    def test_cell_parameters(self):
        for n in range(N):
            self.assertEqual(
                with_cell(a=n, b=1, c=1, d=1, e=1, f=1, g=1, h=1, i=1),
                n + 8)

    def test_dataclass(self):
        for n in range(N):
            t = Ten(a=n, b=1, c=2, d=3, e=4, f=5, g=6, h=7, i=8, j=9)
            self.assertEqual(dataclasses.astuple(t),
                             (n, 1, 2, 3, 4, 5, 6, 7, 8, 9))

    def test_super_init_eleven_keywords(self):
        for n in range(N):
            o = Derived(["-x"], "x", default=n, help="h")
            self.assertEqual(
                o.args,
                (["-x"], "x", None, None, n, None, None, False, "h", None,
                 False))

    def test_method(self):
        m = Meth()
        for n in range(N):
            self.assertEqual(
                m.m(j=n, i=1, h=2, g=3, f=4, e=5, d=6, c=7, b=8, a=9),
                ("Meth", 9, 8, 7, 6, 5, 4, 3, 2, 1, n))

    def test_errors_after_the_site_settled(self):
        def call(fn, **kw):
            return fn(**kw)

        def bad(fn, n):
            if n % 3 == 0:
                return fn(a=1, b=2, c=3, d=4, e=5, f=6, g=7, h=8, i=9, zz=0)
            return fn(a=1, b=2, c=3, d=4, e=5, f=6, g=7, h=8, i=9, j=n)

        for n in range(N):
            if n % 3 == 0:
                with self.assertRaises(TypeError):
                    bad(f12, n)
            else:
                self.assertEqual(bad(f12, n)[9], n)
        for n in range(N):
            with self.assertRaises(TypeError):
                kwonly(n, a=1, b=2, c=3, d=4, e=5, f=6, g=7, h=8)

    def test_rebound_function(self):
        def g(a=0, b=0, c=0, d=0, e=0, f=0, g=0, h=0, i=0):
            return ("old", a, i)

        def h2(a=0, b=0, c=0, d=0, e=0, f=0, g=0, h=0, i=0):
            return ("new", a, i)

        def site(fn, n):
            return fn(a=n, b=1, c=1, d=1, e=1, f=1, g=1, h=1, i=n + 1)

        for n in range(N):
            self.assertEqual(site(g, n), ("old", n, n + 1))
        g.__code__ = h2.__code__
        for n in range(N):
            self.assertEqual(site(g, n), ("new", n, n + 1))
        g.__defaults__ = (5,) * 9
        for n in range(N):
            self.assertEqual(site(g, n), ("new", n, n + 1))


if __name__ == "__main__":
    unittest.main()
