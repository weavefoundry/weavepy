"""Compiled `format(obj)` of an instance whose class keeps
`object.__format__` calls the Python `__str__` (or the `__repr__` that
`object.__str__` calls) directly; the text, a non-string result's
TypeError (worded as `__str__`'s), a raise, a class with its own
`__format__`, an enum member, a format spec, and methods replaced later
match the general call."""

import enum
import unittest


class S:
    def __init__(self, n):
        self.n = n

    def __str__(self):
        return "S%d" % self.n


class R:
    def __repr__(self):
        return "r"


class Bad:
    def __str__(self):
        return 5


class Boom:
    def __str__(self):
        raise KeyError("str")


class F:
    def __format__(self, spec):
        return "F[" + spec + "]"


class Color(enum.Enum):
    RED = 1


class FormatBuiltinDirect(unittest.TestCase):
    def test_text(self):
        s, r, f = S(3), R(), F()
        out = []
        for i in range(3000):
            out.append((format(s), format(r), format(f), format(Color.RED), format(S(i))))
        self.assertEqual(out[7], ("S3", "r", "F[]", "Color.RED", "S7"))
        self.assertEqual(format(f, "x"), "F[x]")

    def test_errors(self):
        for i in range(1000):
            with self.assertRaises(TypeError) as cm:
                format(Bad())
            with self.assertRaises(KeyError):
                format(Boom())
            with self.assertRaises(TypeError):
                format(S(1), ">5")
        self.assertEqual(str(cm.exception), "__str__ returned non-string (type int)")

    def test_replaced(self):
        class K:
            def __str__(self):
                return "one"

        k = K()
        out = []
        for i in range(2000):
            out.append(format(k))
        K.__format__ = lambda self, spec: "two"
        for i in range(2000):
            out.append(format(k))
        self.assertEqual((out.count("one"), out.count("two")), (2000, 2000))


if __name__ == "__main__":
    unittest.main()
