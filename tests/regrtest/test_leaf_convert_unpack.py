"""Frameless leaf evaluations of an f-string's `!r` and `!s` conversions
and of `a, b = seq` unpacking: the reprs of strings (with quotes and
escapes), ints, floats, bools and `None`; `!r` of an instance (its
`__repr__` runs); unpacking tuples and lists, a nested unpack, a wrong
length's ValueError, a non-sequence's TypeError, and swaps through
unpacking, all as the general call gives them."""

import unittest


class R:
    def __init__(self, a, b):
        self.a, self.b = a, b

    def __repr__(self):
        return f"R({self.a!r}, {self.b!s})"


class Inner:
    def __repr__(self):
        return "<inner>"


def first_last(pair):
    a, b = pair
    return f"{b!r}:{a!r}"


def nested(t):
    a, (b, c) = t
    return a + b * c


def swap(t):
    x, y, z = t
    z, x = x, z
    return (x, y, z)


class LeafConvertUnpack(unittest.TestCase):
    def test_reprs(self):
        out = []
        for i in range(3000):
            out.append((repr(R("it's", 2.5)), repr(R('say "hi"\n', None)), repr(R(True, i)), "%r" % (R(Inner(), "s"),)))
        self.assertEqual(out[9], ("R(\"it's\", 2.5)", "R('say \"hi\"\\n', None)", "R(True, 9)", "R(<inner>, s)"))

    def test_unpack(self):
        out = []
        for i in range(3000):
            out.append((first_last((i, "x")), first_last(["y", 1.5]), nested((1, [i, 2])), swap((1, 2, 3))))
        self.assertEqual(out[4], ("'x':4", "1.5:'y'", 9, (3, 2, 1)))
        for i in range(500):
            with self.assertRaises(ValueError) as cm:
                first_last((1, 2, 3))
            with self.assertRaises(TypeError):
                first_last(5)
        self.assertEqual(str(cm.exception), "too many values to unpack (expected 2, got 3)")
        self.assertEqual(first_last("ab"), "'b':'a'")


if __name__ == "__main__":
    unittest.main()
