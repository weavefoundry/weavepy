"""Keyword calls of a `functools.partial` over a small Python function.

A call such as `p(x, c=1)` of a placeholder-free partial whose function is
a pure leaf is evaluated in place, the partial's stored keywords and the
call's bound by name. It must give what the full call gives: a call
keyword overriding a stored one, a keyword that names a positional
parameter, defaults, unexpected or duplicate keywords, a missing
argument, operands the evaluation declines, a replaced `__code__` or
`__defaults__`, a partial subclass, placeholders, and a trace hook.
"""

import functools
import sys
import unittest

ROUNDS = 3000


def fk(a, b=1, *, c=2):
    return a + b + c


def pos3(a, b, c):
    return a * 100 + b * 10 + c


def kwonly(a, *, k):
    return a - k


class Num:
    def __init__(self, v):
        self.v = v

    def __add__(self, other):
        return Num(self.v + (other.v if isinstance(other, Num) else other))

    __radd__ = __add__

    def __eq__(self, other):
        return isinstance(other, Num) and self.v == other.v

    def __repr__(self):
        return f"Num({self.v})"


def run(fn):
    out = None
    for _ in range(ROUNDS):
        out = fn()
    return out


class PartialLeafKeywordTests(unittest.TestCase):
    def test_stored_and_call_keywords(self):
        p = functools.partial(fk, b=5)
        self.assertEqual(run(lambda: p(1, c=1)), 7)
        self.assertEqual(run(lambda: p(1, c=10)), 16)
        self.assertEqual(run(lambda: p(1)), 8)

    def test_call_keyword_overrides_stored(self):
        p = functools.partial(fk, b=5, c=7)
        self.assertEqual(run(lambda: p(1, b=2)), 10)
        self.assertEqual(run(lambda: p(1, c=0, b=0)), 1)
        self.assertEqual(p.keywords, {"b": 5, "c": 7})

    def test_positional_stored(self):
        p = functools.partial(fk, 5)
        self.assertEqual(run(lambda: p(c=3)), 9)
        self.assertEqual(run(lambda: p(b=0, c=0)), 5)
        q = functools.partial(pos3, 1)
        self.assertEqual(run(lambda: q(c=3, b=2)), 123)
        self.assertEqual(run(lambda: q(2, c=3)), 123)

    def test_keyword_names_positional(self):
        p = functools.partial(pos3, c=9)
        self.assertEqual(run(lambda: p(1, b=2)), 129)
        self.assertEqual(run(lambda: p(a=1, b=2)), 129)

    def test_errors(self):
        p = functools.partial(fk, b=5)
        run(lambda: p(1, c=1))
        with self.assertRaises(TypeError):
            p(1, d=1)
        with self.assertRaises(TypeError):
            p(1, 2, b=3)
        with self.assertRaises(TypeError):
            p(c=1)
        q = functools.partial(kwonly, 1)
        self.assertEqual(run(lambda: q(k=3)), -2)
        with self.assertRaises(TypeError):
            q(2, k=3)
        with self.assertRaises(TypeError):
            q()

    def test_declined_operands(self):
        p = functools.partial(fk, b=5)
        run(lambda: p(1, c=1))
        self.assertEqual(p(1.5, c=1), 7.5)
        self.assertEqual(p(Num(1), c=1), Num(7))
        self.assertEqual(p(2**80, c=1), 2**80 + 6)
        with self.assertRaises(TypeError):
            p("x", c=1)
        self.assertEqual(run(lambda: p(1, c=1)), 7)

    def test_code_and_defaults_replaced(self):
        def g(a, b=1, *, c=2):
            return a + b + c

        p = functools.partial(g, b=5)
        self.assertEqual(run(lambda: p(1, c=1)), 7)
        g.__kwdefaults__ = {"c": 100}
        self.assertEqual(p(1), 106)
        self.assertEqual(p(1, c=1), 7)

        def h(a, b=1, *, c=2):
            return a * b * c

        g.__code__ = h.__code__
        self.assertEqual(p(2, c=3), 30)
        self.assertEqual(run(lambda: p(2, c=3)), 30)

    def test_subclass_and_placeholder(self):
        class P(functools.partial):
            pass

        p = P(fk, b=5)
        self.assertEqual(run(lambda: p(1, c=1)), 7)

        class Q(functools.partial):
            # (Through the class: WeavePy's `super().__call__` of a
            # partial passes the wrong first argument, a separate bug.)
            def __call__(self, *args, **kw):
                return ("Q", functools.partial.__call__(self, *args, **kw))

        q = Q(fk, b=5)
        self.assertEqual(run(lambda: q(1, c=1)), ("Q", 7))
        if hasattr(functools, "Placeholder"):
            r = functools.partial(pos3, functools.Placeholder, 2)
            self.assertEqual(run(lambda: r(1, c=3)), 123)

    def test_heap_arguments(self):
        def join(a, b, *, sep):
            return a + sep + b

        p = functools.partial(join, sep="-")
        self.assertEqual(run(lambda: p("x" * 3, "y" * 2, sep="+")), "xxx+yy")
        self.assertEqual(run(lambda: p("a", "b")), "a-b")
        items = [str(i) for i in range(50)]
        self.assertEqual(
            [p(s, s, sep=s) for s in items], [s * 3 for s in items]
        )

    def test_trace_hook(self):
        p = functools.partial(fk, b=5)
        run(lambda: p(1, c=1))
        seen = []

        def tracer(frame, event, arg):
            if event == "call" and frame.f_code is fk.__code__:
                seen.append(dict(frame.f_locals))
            return None

        sys.settrace(tracer)
        try:
            self.assertEqual(p(1, c=1), 7)
        finally:
            sys.settrace(None)
        self.assertEqual(seen, [{"a": 1, "b": 5, "c": 1}])


if __name__ == "__main__":
    unittest.main()
