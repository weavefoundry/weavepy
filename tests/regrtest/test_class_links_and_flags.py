"""A class's `__mro__`, `__bases__`, `__base__`, `__flags__` and
`__annotations__` read in loops long enough to compile, plainly and
through `getattr`: builtin and Python classes, multiple inheritance, a
class whose bases are reassigned, an abstract class's flag, and
annotations made on first read, replaced and missing."""

import abc
import unittest

N = 3000
IS_ABSTRACT = 1 << 20
HEAPTYPE = 1 << 9


class A:
    pass


class B(A):
    x: int
    y: "str"


class C(B, int):
    pass


def links(cls):
    for i in range(N):
        m = cls.__mro__
        b = cls.__bases__
        s = cls.__base__
        f = cls.__flags__
    return m, b, s, f


def links_getattr(cls):
    for i in range(N):
        m = getattr(cls, "__mro__")
        b = getattr(cls, "__bases__", None)
        s = getattr(cls, "__base__")
        f = getattr(cls, "__flags__", None)
    return m, b, s, f


class Links(unittest.TestCase):
    def check(self, cls, mro, bases, base):
        for read in (links, links_getattr):
            m, b, s, f = read(cls)
            self.assertEqual(m, mro)
            self.assertIs(m, cls.__mro__)
            self.assertEqual(b, bases)
            self.assertIs(s, base)
            self.assertEqual(f, cls.__flags__)

    def test_builtin(self):
        self.check(int, (int, object), (object,), object)
        self.check(bool, (bool, int, object), (int,), int)
        self.check(object, (object,), (), None)
        self.assertFalse(int.__flags__ & HEAPTYPE)

    def test_python(self):
        self.check(A, (A, object), (object,), object)
        self.check(B, (B, A, object), (A,), A)
        self.check(C, (C, B, A, int, object), (B, int), int)
        self.assertTrue(B.__flags__ & HEAPTYPE)

    def test_reassigned_bases(self):
        class D(A):
            pass

        class E:
            pass

        class F(D):
            pass

        self.check(D, (D, A, object), (A,), A)
        self.check(F, (F, D, A, object), (D,), D)
        D.__bases__ = (E,)
        self.check(D, (D, E, object), (E,), E)
        # (A subclass's links move with its base's.)
        self.check(F, (F, D, E, object), (D,), D)

    def test_abc_metaclass(self):
        class G(abc.ABC):
            pass

        class H(G, int):
            pass

        self.check(G, (G, abc.ABC, object), (abc.ABC,), abc.ABC)
        self.check(H, (H, G, abc.ABC, int, object), (G, int), int)

    def test_abstract_flag(self):
        class Shape(abc.ABC):
            @abc.abstractmethod
            def area(self): ...

        class Square(Shape):
            def area(self):
                return 1

        for i in range(N):
            a = Shape.__flags__
            c = getattr(Square, "__flags__")
        self.assertTrue(a & IS_ABSTRACT)
        self.assertFalse(c & IS_ABSTRACT)


class Annotations(unittest.TestCase):
    def test_read_and_replaced(self):
        class P:
            x: int

        def read(cls):
            for i in range(N):
                a = cls.__annotations__
                g = getattr(cls, "__annotations__")
            return a, g

        a, g = read(P)
        self.assertEqual(a, {"x": int})
        self.assertIs(a, g)
        self.assertIs(a, P.__annotations__)
        P.__annotations__ = {"y": str}
        a, g = read(P)
        self.assertEqual(a, {"y": str})
        self.assertIs(a, g)
        del P.__annotations__
        self.assertEqual(read(P)[0], {})

    def test_inherited_and_missing(self):
        class Q(B):
            pass

        class R:
            pass

        for i in range(N):
            q = Q.__annotations__
            r = R.__annotations__
            b = B.__annotations__
        self.assertEqual(q, {})
        self.assertEqual(r, {})
        self.assertEqual(b, {"x": int, "y": "str"})
        with self.assertRaises(AttributeError):
            int.__annotations__
        self.assertIsNone(getattr(int, "__annotations__", None))


if __name__ == "__main__":
    unittest.main()
