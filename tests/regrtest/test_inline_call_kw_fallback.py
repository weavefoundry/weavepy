"""Keyword calls at a site whose callee changes.

A keyword call site with a body compiled in line falls back to the direct
keyword entry for any other callee; the binding, defaults and errors must
stay CPython's.
"""

import unittest

N = 3000


def f(a, *, b=1, c=2):
    return (a, b, c)


def g(a, b=10, c=20):
    return [a, b, c]


def h(a, **kw):
    return (a, sorted(kw.items()))


def call_kw(fn, n):
    out = None
    for i in range(n):
        out = fn(i, c=i + 1)
    return out


class InlineCallKwFallbackTest(unittest.TestCase):
    def test_callee_changes(self):
        self.assertEqual(call_kw(f, N), (N - 1, 1, N))
        self.assertEqual(call_kw(g, N), [N - 1, 10, N])
        self.assertEqual(call_kw(h, N), (N - 1, [("c", N)]))
        self.assertEqual(call_kw(f, N), (N - 1, 1, N))

    def test_bad_keyword(self):
        def k(a, b=0):
            return a + b

        call_kw(f, N)
        with self.assertRaises(TypeError):
            call_kw(k, 1)

    def test_defaults_replaced(self):
        def m(a, b=1, c=2):
            return (a, b, c)

        self.assertEqual(call_kw(m, N), (N - 1, 1, N))
        m.__defaults__ = (5, 6)
        self.assertEqual(call_kw(m, N), (N - 1, 5, N))

    def test_builtin_callee(self):
        self.assertEqual(call_kw(f, N), (N - 1, 1, N))

        class R:
            def __init__(self, a, c):
                self.v = a * c

        self.assertEqual(call_kw(R, N).v, (N - 1) * N)


if __name__ == "__main__":
    unittest.main()
