"""Constant slices of text inside callbacks that native code calls (`str()`
of an object whose `__str__` slices, a sort key): ASCII runs, bounds past
the end, empty and whole slices, and the shapes that take the general
path (negative bounds, a step, non-ASCII text, a `str` subclass)."""

import unittest

N = 3000


class Hexy:
    def __init__(self, h):
        self.h = h

    def __str__(self):
        h = self.h
        return h[:8] + "-" + h[8:12] + "-" + h[12:16] + "-" + h[16:20] + "-" + h[20:]


class Odd:
    def __init__(self, s):
        self.s = s

    def __str__(self):
        s = self.s
        return s[2:100] + "|" + s[5:2] + "|" + s[0:] + "|" + s[-3:] + "|" + s[::2]


class Sub(str):
    pass


class LeafAsciiSlices(unittest.TestCase):
    def test_uuid_shape(self):
        h = "0123456789abcdef0123456789abcdef"
        want = "01234567-89ab-cdef-0123-456789abcdef"
        x = Hexy(h)
        for i in range(N):
            self.assertEqual(str(x), want)

    def test_bounds(self):
        for text in ("abcdefgh", "ab", "", "café au lait"):
            want = text[2:100] + "|" + text[5:2] + "|" + text[0:] + "|" + text[-3:] + "|" + text[::2]
            x = Odd(text)
            for i in range(N):
                self.assertEqual(str(x), want)
        x = Odd(Sub("abcdefgh"))
        for i in range(N):
            self.assertEqual(str(x), "cdefgh||abcdefgh|fgh|aceg")

    def test_sort_keys(self):
        keys = sorted(["bbb", "aab", "abc"], key=lambda t: t[1:])
        self.assertEqual(keys, ["aab", "bbb", "abc"])
        for i in range(N):
            self.assertEqual(sorted(["zz", "ay", "bx"], key=lambda t: t[1:5]), ["bx", "ay", "zz"])
            self.assertEqual(sorted(["b", "", "a"], key=lambda t: t[0:1]), ["", "a", "b"])


if __name__ == "__main__":
    unittest.main()
