"""Compiled `str(obj)`, `repr(obj)` and `len(obj)` of an instance whose
class's Python `__str__`, `__repr__` or `__len__` is a warm pure leaf
evaluate it in place; the results, attribute reads in the body, a
repr-only class's `str()`, temporaries as arguments, results of the
wrong type (the protocols' errors, worded as CPython words them), a
negative or `bool` length, a body that raises, and a method replaced
later match the general call."""

import unittest


class P:
    def __init__(self, name, n):
        self.name = name
        self.n = n

    def __str__(self):
        return self.name

    def __repr__(self):
        return "P(" + self.name + ")"

    def __len__(self):
        return self.n


class OnlyRepr:
    def __repr__(self):
        return "only"


class BadStr:
    def __str__(self):
        return 3

    def __repr__(self):
        return None

    def __len__(self):
        return "x"


class Neg:
    def __len__(self):
        return -1


class Flag:
    def __len__(self):
        return True


class Raises:
    def __str__(self):
        return self.missing


class LeafStrReprLenInPlace(unittest.TestCase):
    def test_results(self):
        p = P("a", 4)
        o = OnlyRepr()
        out = []
        for i in range(3000):
            out.append((str(p), repr(p), len(p), str(o), len(Flag())))
        self.assertEqual(set(out), {("a", "P(a)", 4, "only", 1)})
        temps = [str(P("t%d" % i, i)) for i in range(2000)]
        self.assertEqual(temps[7], "t7")
        lens = [len(P("x", i)) for i in range(2000)]
        self.assertEqual(lens[9], 9)

    def test_errors(self):
        b = BadStr()
        for i in range(1000):
            with self.assertRaises(TypeError) as cm:
                str(b)
            self.assertEqual(str(cm.exception), "__str__ returned non-string (type int)")
            with self.assertRaises(TypeError) as cm:
                repr(b)
            self.assertEqual(str(cm.exception), "__repr__ returned non-string (type NoneType)")
            with self.assertRaises(TypeError):
                len(b)
            with self.assertRaises(ValueError) as cm:
                len(Neg())
            self.assertEqual(str(cm.exception), "__len__() should return >= 0")
            with self.assertRaises(AttributeError):
                str(Raises())

    def test_replaced(self):
        class K:
            def __str__(self):
                return "one"

        k = K()
        out = []
        for i in range(2000):
            out.append(str(k))
        K.__str__ = lambda self: "two"
        for i in range(2000):
            out.append(str(k))
        self.assertEqual((out.count("one"), out.count("two")), (2000, 2000))


if __name__ == "__main__":
    unittest.main()
