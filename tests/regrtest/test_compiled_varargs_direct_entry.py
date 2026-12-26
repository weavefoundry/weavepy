"""Compiled code entering functions that take `*args` directly.

Once such a function (with neither `**kwargs` nor keyword-only parameters)
is warm, compiled callers bind its arguments themselves: the surplus moves
into the `*args` tuple, missing positionals take their defaults, and an
empty tuple stands in when nothing is left over. Methods, closures,
recursion, errors and constructors whose `__init__` takes `*args` must
all keep CPython's behavior.
"""

import gc
import sys
import unittest
import weakref


def star(*args):
    return args


def first(x, *rest):
    return (x, rest)


def defaulted(x, y=10, *rest):
    return (x, y, rest)


def raises(*args):
    if args and args[0] < 0:
        raise ValueError(args)
    return len(args)


def depth(n, *acc):
    if n == 0:
        return acc
    return depth(n - 1, n, *acc)


def make_closure(k):
    def inner(*args):
        return sum(args) + k

    return inner


class Item:
    pass


class Methods:
    def __init__(self, base):
        self.base = base

    def add(self, *args):
        return self.base + sum(args)


class Collect:
    def __init__(self, *args):
        self.args = args
        self.n = len(args)


class Mixed:
    def __init__(self, a, *rest):
        self.a = a
        self.rest = rest
        if a < 0:
            raise ValueError(a)


class VarargsDirectEntryTests(unittest.TestCase):
    def test_counts(self):
        for i in range(3000):
            self.assertEqual(star(), ())
            self.assertEqual(star(i), (i,))
            self.assertEqual(star(i, 1, 2, 3, 4, 5, 6, 7, 8, 9), (i, 1, 2, 3, 4, 5, 6, 7, 8, 9))
            self.assertEqual(first(i), (i, ()))
            self.assertEqual(first(i, 1), (i, (1,)))

    def test_defaults(self):
        for i in range(3000):
            self.assertEqual(defaulted(i), (i, 10, ()))
            self.assertEqual(defaulted(i, 2), (i, 2, ()))
            self.assertEqual(defaulted(i, 2, 3, 4), (i, 2, (3, 4)))
        with self.assertRaises(TypeError):
            defaulted()

    def test_heap_items_survive(self):
        for _ in range(3000):
            a, b = Item(), [1, 2]
            got = star(a, b, "x" * 3)
            self.assertIs(got[0], a)
            self.assertIs(got[1], b)
        obj = Item()
        ref = weakref.ref(obj)
        kept = star(obj)
        del obj
        gc.collect()
        self.assertIsNotNone(ref())
        del kept
        gc.collect()
        self.assertIsNone(ref())

    def test_errors(self):
        for i in range(3000):
            self.assertEqual(raises(i, i), 2)
        with self.assertRaises(ValueError) as cm:
            raises(-1, 2)
        self.assertEqual(cm.exception.args, ((-1, 2),))

    def test_recursion(self):
        for _ in range(300):
            self.assertEqual(depth(5), (1, 2, 3, 4, 5))
        with self.assertRaises(RecursionError):
            depth(sys.getrecursionlimit() + 100)

    def test_closures_and_methods(self):
        fns = [make_closure(k) for k in range(3)]
        m = Methods(100)
        for i in range(3000):
            for k, f in enumerate(fns):
                self.assertEqual(f(i, 1), i + 1 + k)
            self.assertEqual(m.add(), 100)
            self.assertEqual(m.add(i, 1), 101 + i)

    def test_constructors(self):
        for i in range(3000):
            c = Collect(i, "a")
            self.assertEqual((c.args, c.n), ((i, "a"), 2))
            self.assertEqual(Collect().args, ())
            m = Mixed(i, 1, 2)
            self.assertEqual((m.a, m.rest), (i, (1, 2)))
            self.assertEqual(Mixed(i).rest, ())
        with self.assertRaises(ValueError):
            Mixed(-1, 2)
        with self.assertRaises(TypeError):
            Mixed()

    def test_keyword_and_spread_calls(self):
        args = (1, 2, 3)
        for i in range(3000):
            self.assertEqual(star(*args), args)
            self.assertEqual(first(x=i), (i, ()))
            self.assertEqual(Collect(*args).n, 3)


if __name__ == "__main__":
    unittest.main()
