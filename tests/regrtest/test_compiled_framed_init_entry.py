"""Constructors whose `__init__` runs in a frame, entered from compiled code.

Once a class's calls settle on an `__init__` that is neither store-only nor
a leaf, compiled callers allocate the instance and enter the `__init__`
directly, as they call a function. The instance, `__init__`'s errors and
return value, defaults, closures, redefinitions and subclasses must all
keep CPython's behavior while that path is warm.
"""

import gc
import sys
import unittest


def helper(x):
    return x


class Point:
    __slots__ = ("x", "y", "n")

    def __init__(self, x, y=0):
        self.x = x
        self.y = helper(y)
        self.n = len(str(x))


class Plain:
    def __init__(self, a, b):
        self.a = a
        self.b = helper(b)
        self.total = a + b


class Sub(Plain):
    pass


class Raises:
    def __init__(self, v):
        if v < 0:
            raise ValueError(v)
        self.v = helper(v)


class ReturnsValue:
    def __init__(self, v):
        self.v = helper(v)
        if v == 7:
            return 1


def make_closure_class(k):
    class Closed:
        def __init__(self, v):
            self.v = helper(v) + k

    return Closed


class Escapes:
    seen = []

    def __init__(self, v):
        self.v = helper(v)
        Escapes.seen.append(self)


class Recurse:
    def __init__(self, n):
        self.child = Recurse(n - 1) if n else None
        self.n = helper(n)


class FramedInitEntryTests(unittest.TestCase):
    def test_instances_and_defaults(self):
        for i in range(3000):
            p = Point(i)
            self.assertIs(type(p), Point)
            self.assertEqual((p.x, p.y, p.n), (i, 0, len(str(i))))
            q = Point(i, i + 1)
            self.assertEqual(q.y, i + 1)
            r = Plain(i, 2)
            self.assertEqual((r.a, r.b, r.total), (i, 2, i + 2))

    def test_subclass(self):
        for i in range(3000):
            s = Sub(i, 1)
            self.assertIs(type(s), Sub)
            self.assertEqual(s.total, i + 1)
            p = Plain(i, 1)
            self.assertIs(type(p), Plain)

    def test_errors_in_init(self):
        for i in range(3000):
            self.assertEqual(Raises(i).v, i)
        try:
            Raises(-5)
        except ValueError as e:
            exc = e
        else:
            self.fail("no ValueError")
        self.assertEqual(exc.args, (-5,))
        tb = exc.__traceback__
        names = []
        while tb is not None:
            names.append(tb.tb_frame.f_code.co_name)
            tb = tb.tb_next
        self.assertEqual(names[-1], "__init__")

    def test_init_returning_a_value(self):
        for i in range(3000):
            if i != 7:
                self.assertEqual(ReturnsValue(i).v, i)
        with self.assertRaisesRegex(TypeError, "__init__"):
            ReturnsValue(7)

    def test_wrong_argument_count(self):
        for i in range(3000):
            Plain(i, i)
        with self.assertRaises(TypeError):
            Plain(1)
        with self.assertRaises(TypeError):
            Plain(1, 2, 3)

    def test_closures(self):
        for k in range(3):
            cls = make_closure_class(k)
            for i in range(2000):
                self.assertEqual(cls(i).v, i + k)

    def test_redefined_init(self):
        class Box:
            def __init__(self, v):
                self.v = helper(v)

        for i in range(3000):
            self.assertEqual(Box(i).v, i)

        def other(self, v):
            self.v = helper(v) * 2

        Box.__init__ = other
        for i in range(3000):
            self.assertEqual(Box(i).v, 2 * i)

        def new(cls, v):
            inst = object.__new__(cls)
            inst.made = True
            return inst

        Box.__new__ = new
        b = Box(5)
        self.assertTrue(b.made)
        self.assertEqual(b.v, 10)

    def test_instances_escape_and_die(self):
        Escapes.seen.clear()
        for i in range(3000):
            Escapes(i)
        self.assertEqual([e.v for e in Escapes.seen], list(range(3000)))
        Escapes.seen.clear()
        gc.collect()

    def test_recursion(self):
        for _ in range(300):
            r = Recurse(10)
            depth = 0
            while r is not None:
                depth += 1
                r = r.child
            self.assertEqual(depth, 11)
        limit = sys.getrecursionlimit()
        with self.assertRaises(RecursionError):
            Recurse(limit + 100)

    def test_keyword_and_star_calls(self):
        args = (1, 2)
        for i in range(3000):
            self.assertEqual(Plain(*args).total, 3)
            self.assertEqual(Plain(a=i, b=1).total, i + 1)


if __name__ == "__main__":
    unittest.main()
