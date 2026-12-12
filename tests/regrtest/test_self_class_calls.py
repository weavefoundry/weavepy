"""Calls of self.__class__(...) in compiled code.

The load is method-style (a call follows), and object's descriptor
answers it unless the class or the instance says otherwise: a property or
plain attribute named __class__, a __getattribute__, or a class assigned
to the instance.
"""

import enum
import unittest

N = 3000


class V:
    def __init__(self, x):
        self.x = x

    def same(self):
        return self.__class__(self.x + 1)


class S:
    __slots__ = ("x",)

    def __init__(self, x):
        self.x = x

    def same(self):
        return self.__class__(self.x + 1)


def run(obj, n=N):
    r = None
    for _ in range(n):
        r = obj.same()
    return r


class SelfClassCallsTest(unittest.TestCase):
    def test_plain(self):
        r = run(V(1))
        self.assertIs(type(r), V)
        self.assertEqual(r.x, 2)
        r = run(S(1))
        self.assertIs(type(r), S)
        self.assertEqual(r.x, 2)

    def test_subclass(self):
        class W(V):
            pass

        self.assertIs(type(run(W(1))), W)
        self.assertIs(type(run(V(1))), V)

    def test_assigned_class(self):
        class A(V):
            pass

        class B(V):
            pass

        a = A(1)
        self.assertIs(type(run(a)), A)
        a.__class__ = B
        self.assertIs(type(run(a, 10)), B)

    def test_class_property(self):
        class Fake(V):
            @property
            def __class__(self):
                return lambda x: ("fake", x)

        self.assertIs(type(run(V(1))), V)
        self.assertEqual(run(Fake(1)), ("fake", 2))

    def test_getattribute_added_later(self):
        class L(V):
            pass

        def ga(self, name):
            if name == "__class__":
                return lambda x: ("late", x)
            return object.__getattribute__(self, name)

        self.assertIs(type(run(L(1))), L)
        L.__getattribute__ = ga
        self.assertEqual(run(L(1), 10), ("late", 2))
        del L.__getattribute__
        self.assertIs(type(run(L(1), 10)), L)

    def test_getattribute(self):
        class G(V):
            def __getattribute__(self, name):
                if name == "__class__":
                    return lambda x: ("ga", x)
                return object.__getattribute__(self, name)

        self.assertEqual(run(G(1)), ("ga", 2))

    def test_flag_operators(self):
        class Perm(enum.Flag):
            R = 4
            W = 2
            X = 1

        r = None
        for _ in range(N):
            r = (Perm.R | Perm.W) & Perm.W
        self.assertIs(r, Perm.W)
        self.assertEqual(Perm.R | Perm.X, Perm(5))
        self.assertEqual(~Perm.R, Perm.W | Perm.X)


if __name__ == "__main__":
    unittest.main()
