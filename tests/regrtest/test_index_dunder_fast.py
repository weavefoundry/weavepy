"""An instance used as an index (`xs[obj]`, `range(obj)`, slices) whose
class's `__index__` is a Python function: found on the class and, when a
pure leaf, evaluated in place; the items, negative indexes, an index out
of range (IndexError), a raising `__index__`, a non-int result's
TypeError, an `int` subclass result, a `bool` result, and a method
replaced later all match the general protocol."""

import unittest


class I:
    def __init__(self, v):
        self.v = v

    def __index__(self):
        return self.v


class Boom:
    def __index__(self):
        raise KeyError("index")


class Bad:
    def __index__(self):
        return "x"


class MyInt(int):
    pass


class Sub:
    def __index__(self):
        return MyInt(2)


class Flag:
    def __index__(self):
        return True


class IndexDunderFast(unittest.TestCase):
    def test_items(self):
        xs, t, s = [10, 20, 30, 40], (1, 2, 3), "abcd"
        out = []
        for i in range(3000):
            k = I(i % 4)
            out.append((xs[k], t[I(-1)], s[k], len(range(k)), xs[I(1):I(3)], xs[Sub()], xs[Flag()]))
        self.assertEqual(out[5], (20, 3, "b", 1, [20, 30], 30, 20))

    def test_errors(self):
        xs = [1, 2]
        for i in range(500):
            with self.assertRaises(IndexError):
                xs[I(5)]
            with self.assertRaises(KeyError):
                xs[Boom()]
            with self.assertRaises(TypeError) as cm:
                xs[Bad()]
            with self.assertRaises(TypeError):
                range(Bad())
        self.assertEqual(str(cm.exception), "__index__ returned non-int (type str)")

    def test_replaced(self):
        class K:
            def __index__(self):
                return 0

        xs, k, out = ["a", "b"], K(), []
        for i in range(2000):
            out.append(xs[k])
        K.__index__ = lambda self: 1
        for i in range(2000):
            out.append(xs[k])
        self.assertEqual((out.count("a"), out.count("b")), (2000, 2000))


if __name__ == "__main__":
    unittest.main()
