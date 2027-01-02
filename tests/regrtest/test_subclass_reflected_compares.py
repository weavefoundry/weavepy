"""Comparisons of an instance with one of a strict subclass call the
subclass's reflected method first, and a method answering
`NotImplemented` against a builtin scalar falls back to identity for `==`
and `!=` (and raises for an ordering), the same in every tier."""

import unittest

N = 3000


class P:
    def __init__(self, x):
        self.x = x

    def __eq__(self, other):
        return self.x == other.x

    def __lt__(self, other):
        return self.x < other.x

    __hash__ = None


class Q(P):
    pass


class QOverride(P):
    def __eq__(self, other):
        return "Q" if False else self.x + 100 == other.x

    __hash__ = None


class LtOnly:
    def __init__(self, x):
        self.x = x

    def __lt__(self, other):
        return self.x < other.x


class LtOnlySub(LtOnly):
    pass


class GtSub(LtOnly):
    def __gt__(self, other):
        return True


class R:
    def __init__(self, x):
        self.x = x

    def __eq__(self, other):
        if not isinstance(other, R):
            return NotImplemented
        return self.x == other.x

    __hash__ = None


class RNe(R):
    def __ne__(self, other):
        if not isinstance(other, R):
            return NotImplemented
        return self.x != other.x


class MyInt(int):
    def __eq__(self, other):
        return "myint"

    __hash__ = int.__hash__


class SubclassReflectedTests(unittest.TestCase):
    def test_inherited_eq(self):
        p, q, q2 = P(1), Q(1), Q(2)
        self.assertEqual(sum(p == q for _ in range(N)), N)
        self.assertEqual(sum(p == q2 for _ in range(N)), 0)
        self.assertEqual(sum(q == p for _ in range(N)), N)

    def test_overriding_eq_called_first(self):
        p, q = P(101), QOverride(1)
        self.assertEqual(sum(p == q for _ in range(N)), N)
        self.assertEqual(sum(q == p for _ in range(N)), N)
        p2 = P(1)
        self.assertEqual(sum(p2 == q for _ in range(N)), 0)

    def test_ordering_reflected(self):
        a, b = LtOnly(1), LtOnlySub(2)
        self.assertEqual(sum(a < b for _ in range(N)), N)
        self.assertEqual(sum(b < a for _ in range(N)), 0)
        g = GtSub(0)
        self.assertEqual(sum(a < g for _ in range(N)), N)

    def test_ne_of_subclass(self):
        p, q = P(1), Q(2)
        self.assertEqual(sum(p != q for _ in range(N)), N)
        self.assertEqual(sum(p != Q(1) for _ in range(N // 10)), 0)


class NotImplementedScalarTests(unittest.TestCase):
    def test_eq_scalars(self):
        r = R(1)
        for other in (1, True, 1.0, "1", None):
            self.assertEqual(sum(r == other for _ in range(N)), 0, other)
            self.assertEqual(sum(r != other for _ in range(N)), N, other)

    def test_own_ne(self):
        r = RNe(1)
        self.assertEqual(sum(r != 1 for _ in range(N)), N)
        self.assertEqual(sum(r == 1 for _ in range(N)), 0)
        self.assertEqual(sum(r != RNe(1) for _ in range(N)), 0)

    def test_instances_still_compare(self):
        r = R(1)
        self.assertEqual(sum(r == R(1) for _ in range(N)), N)
        self.assertEqual(sum(r == R(2) for _ in range(N)), 0)

    def test_int_subclass_reflected(self):
        r, m = R(1), MyInt(1)
        self.assertEqual([r == m for _ in range(N)][-1], "myint")

    def test_ordering_raises(self):
        r = R(1)
        for _ in range(N // 10):
            with self.assertRaises(TypeError):
                r < 1

    def test_identity_of_same_object(self):
        r = R(1)
        self.assertEqual(sum(r == r for _ in range(N)), N)

    def test_mixed_sequence(self):
        r = R(5)
        items = [1, "a", None, 2.5, R(5), True] * 50
        self.assertEqual([r == x for x in items].count(True), 50)
        self.assertEqual([x == r for x in items].count(True), 50)
        self.assertEqual(items.count(r), 50)


if __name__ == "__main__":
    unittest.main()
