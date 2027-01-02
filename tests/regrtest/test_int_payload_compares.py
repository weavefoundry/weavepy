"""Comparisons of int-valued instances (IntEnum and IntFlag members, int
subclasses) with each other and with ints.

Their values compare in place while the classes keep int's comparison
methods; a class that defines or later gains its own must be called.
"""

import enum
import inspect
import unittest

N = 3000


class E(enum.IntEnum):
    A = 1
    B = 2


class F(enum.IntFlag):
    R = 4
    W = 2


class I(int):
    pass


class Loud(int):
    def __eq__(self, other):
        return "eq"

    def __lt__(self, other):
        return "lt"

    __hash__ = int.__hash__


class IntPayloadComparesTest(unittest.TestCase):
    def test_members(self):
        a, b = E.A, E.B
        for _ in range(N):
            r = (a == b, a != b, a < b, a <= b, a > b, a >= b, a == a, b > a)
        self.assertEqual(r, (False, True, True, True, False, False, True, True))
        for _ in range(N):
            r = (a == 1, 1 == a, a < 2, 2 > a, b >= 2, 0 < a)
        self.assertEqual(r, (True, True, True, True, True, True))
        self.assertEqual([x for x in (E.A, E.B) if x == E.B], [E.B])

    def test_mixed_classes(self):
        for _ in range(N):
            r = (E.A == I(1), I(2) == E.B, F.W == E.B, F.R > E.B, E.A < F.W)
        self.assertEqual(r, (True, True, True, True, True))
        self.assertEqual(E.A == True, True)
        self.assertEqual(E.B == 2.0, True)

    def test_parameter_kinds(self):
        K = inspect.Parameter
        kinds = [K.POSITIONAL_ONLY, K.POSITIONAL_OR_KEYWORD, K.VAR_POSITIONAL,
                 K.KEYWORD_ONLY, K.VAR_KEYWORD]
        for _ in range(N // 10):
            r = [k == K.VAR_POSITIONAL for k in kinds]
            s = [k < K.KEYWORD_ONLY for k in kinds]
        self.assertEqual(r, [False, False, True, False, False])
        self.assertEqual(s, [True, True, True, False, False])
        sig = inspect.signature(lambda a, b=1, *c, d, **e: None)
        for _ in range(N // 10):
            ba = sig.bind(1, d=2)
        self.assertEqual(ba.arguments, {"a": 1, "d": 2})

    def test_own_methods(self):
        x, y = Loud(1), Loud(2)
        for _ in range(N):
            r = (x == y, x < y, x == 1, 1 == x, x != y)
        self.assertEqual(r, ("eq", "lt", "eq", "eq", True))
        self.assertEqual(I(3) < Loud(1), False)
        self.assertIs(Loud(1) > I(3), False)

    def test_method_added_later(self):
        class G(int):
            pass

        a, b = G(1), G(2)
        for _ in range(N):
            self.assertTrue(a < b)
            self.assertFalse(a == b)
        G.__lt__ = lambda self, other: "late"
        G.__eq__ = lambda self, other: "late-eq"
        self.assertEqual(a < b, "late")
        self.assertEqual(a == b, "late-eq")
        self.assertEqual(a == 1, "late-eq")
        self.assertEqual(1 == a, "late-eq")
        del G.__lt__
        del G.__eq__
        self.assertTrue(a < b)
        self.assertFalse(a == b)

    def test_reflected_subclass(self):
        class Base(int):
            pass

        class Sub(Base):
            def __gt__(self, other):
                return "sub-gt"

        x, y = Base(1), Sub(2)
        for _ in range(N):
            r = x < y
        self.assertEqual(r, "sub-gt")


if __name__ == "__main__":
    unittest.main()
