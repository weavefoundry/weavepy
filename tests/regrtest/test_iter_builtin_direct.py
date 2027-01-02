"""Compiled `iter(obj)` of an instance whose class's `__iter__` is a
Python function calls it directly (in place when a warm pure leaf); the
iterators, a generator `__iter__`, a result that isn't an iterator (the
`TypeError` CPython words), a raise, and a method replaced later match
the general call."""

import unittest


class Box:
    def __init__(self, xs):
        self.xs = xs

    def __iter__(self):
        return iter(self.xs)


class Gen:
    def __iter__(self):
        yield 1
        yield 2


class Bad:
    def __iter__(self):
        return [1]


class Boom:
    def __iter__(self):
        raise KeyError("iter")


class IterBuiltinDirect(unittest.TestCase):
    def test_iterators(self):
        b = Box([1, 2, 3])
        g = Gen()
        total = 0
        for i in range(3000):
            it = iter(b)
            total += next(it) + next(it)
            total += sum(iter(g))
        self.assertEqual(total, 3000 * 6)

    def test_errors(self):
        for i in range(1000):
            with self.assertRaises(TypeError) as cm:
                iter(Bad())
            with self.assertRaises(KeyError):
                iter(Boom())
        self.assertEqual(str(cm.exception), "iter() returned non-iterator of type 'list'")

    def test_replaced(self):
        class K:
            def __iter__(self):
                return iter("a")

        k = K()
        out = []
        for i in range(2000):
            out.append(next(iter(k)))
        K.__iter__ = lambda self: iter("b")
        for i in range(2000):
            out.append(next(iter(k)))
        self.assertEqual((out.count("a"), out.count("b")), (2000, 2000))


if __name__ == "__main__":
    unittest.main()
