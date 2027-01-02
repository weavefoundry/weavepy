"""Named tuple construction at a compiled call site.

`P(a, b)` in hot code builds the tuple its generated `__new__` would,
with the fields the call leaves out taken from the defaults as they stand;
a subclass with its own `__new__`, a replaced `__new__`, an argument
count the function rejects, and a profile function all see the full call.
"""

import collections
import sys
import unittest

P = collections.namedtuple("P", "x y")
D = collections.namedtuple("D", "a b c", defaults=(2, 3))


class Sub(P):
    __slots__ = ()

    def total(self):
        return self.x + self.y


class OwnNew(P):
    def __new__(cls, x, y):
        return super().__new__(cls, x * 10, y * 10)


class NamedTupleTypeSiteTest(unittest.TestCase):
    def test_plain(self):
        out = [P(i, i + 1) for i in range(500)]
        self.assertEqual(out[7], (7, 8))
        self.assertIs(type(out[7]), P)
        self.assertEqual(out[7].y, 8)

    def test_defaults(self):
        out = [D(i) for i in range(500)]
        self.assertEqual(out[3], (3, 2, 3))
        out = [D(i, 9) for i in range(500)]
        self.assertEqual(out[3], (3, 9, 3))

    def test_defaults_replaced(self):
        E = collections.namedtuple("E", "a b", defaults=(1,))
        got = []
        for i in range(400):
            if i == 200:
                E.__new__.__defaults__ = (5,)
            got.append(E(i).b)
        self.assertEqual(got[:200], [1] * 200)
        self.assertEqual(got[200:], [5] * 200)

    def test_subclass(self):
        out = [Sub(i, 2) for i in range(500)]
        self.assertIs(type(out[1]), Sub)
        self.assertEqual(out[1].total(), 3)

    def test_own_new(self):
        out = [OwnNew(i, 1) for i in range(500)]
        self.assertEqual(out[2], (20, 10))

    def test_too_many_and_too_few(self):
        for i in range(300):
            with self.assertRaises(TypeError):
                P(1, 2, 3)
            with self.assertRaises(TypeError):
                P(1)

    def test_new_replaced(self):
        F = collections.namedtuple("F", "a b")
        orig = F.__new__
        got = []
        for i in range(400):
            if i == 200:
                F.__new__ = staticmethod(lambda cls, a, b: orig(cls, b, a))
            got.append(F(i, -i))
        self.assertEqual(got[10], (10, -10))
        self.assertEqual(got[210], (-210, 210))

    def test_profile_sees_new(self):
        G = collections.namedtuple("G", "a b")

        def make(n):
            return [G(i, i) for i in range(n)]

        make(500)
        calls = []

        def prof(frame, event, arg):
            if event == "call" and frame.f_code is G.__new__.__code__:
                calls.append(1)

        sys.setprofile(prof)
        try:
            make(5)
        finally:
            sys.setprofile(None)
        self.assertEqual(len(calls), 5)


if __name__ == "__main__":
    unittest.main()
