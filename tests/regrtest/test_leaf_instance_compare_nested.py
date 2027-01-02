"""Comparisons of two instances inside pure methods (leaf evaluations),
run as nested calls of the instances' own comparison methods:
`total_ordering`'s derived methods, an `__eq__` comparing instance
fields, `NotImplemented` and non-bool answers, a raising method, a
self-recursive `__eq__`, nesting deeper than the nested-call limit, and a
comparison next to a store."""

import functools
import unittest

N = 3000


@functools.total_ordering
class V:
    def __init__(self, v):
        self.v = v

    def __eq__(self, o):
        return self.v == o.v

    def __lt__(self, o):
        return self.v < o.v


class P:
    def __init__(self, x, y):
        self.x = x
        self.y = y

    def __eq__(self, o):
        return self.x == o.x and self.y == o.y


class Box:
    def __init__(self, p):
        self.p = p

    def __eq__(self, o):
        return self.p == o.p


class Outer:
    def __init__(self, b):
        self.b = b

    def __eq__(self, o):
        return self.b == o.b


class Top:
    def __init__(self, o):
        self.o = o

    def __eq__(self, other):
        return self.o == other.o


class NI:
    def __eq__(self, o):
        return NotImplemented


class HoldsNI:
    def __init__(self):
        self.n = NI()

    def __eq__(self, o):
        return self.n == o.n


class Num:
    def __init__(self, v):
        self.v = v

    def __eq__(self, o):
        return self.v - o.v


class HoldsNum:
    def __init__(self, v):
        self.n = Num(v)

    def __eq__(self, o):
        return self.n == o.n


class Bad:
    def __eq__(self, o):
        raise KeyError("bad")


class HoldsBad:
    def __init__(self):
        self.b = Bad()

    def __eq__(self, o):
        return self.b == o.b


class Rec:
    def __init__(self, nxt):
        self.nxt = nxt

    def __eq__(self, o):
        return self.nxt == o.nxt


class Tracker:
    def __init__(self, p):
        self.p = p
        self.seen = 0

    def same(self, o):
        self.seen = self.seen + 1
        return self.p == o.p


class NestedCompareTests(unittest.TestCase):
    def test_total_ordering(self):
        vs = [V(i % 7) for i in range(10)]
        for _ in range(N // 10):
            self.assertEqual(max(vs).v, 6)
            self.assertEqual(min(vs).v, 0)
        a, b = V(1), V(2)
        for _ in range(N):
            self.assertTrue(b > a)
            self.assertFalse(a > b)
            self.assertFalse(a > a)
            self.assertTrue(a >= a)
            self.assertTrue(a <= b)

    def test_field_equality(self):
        for _ in range(N):
            self.assertTrue(Box(P(1, 2)) == Box(P(1, 2)))
            self.assertFalse(Box(P(1, 2)) == Box(P(1, 3)))
            self.assertTrue(Box(P(1, 2)) != Box(P(2, 2)))
        boxes = [Box(P(i, i)) for i in range(10)]
        for _ in range(N // 10):
            self.assertEqual(boxes.index(Box(P(7, 7))), 7)
            self.assertIn(Box(P(3, 3)), boxes)

    def test_deep_nesting(self):
        a = Top(Outer(Box(P(1, 2))))
        b = Top(Outer(Box(P(1, 2))))
        c = Top(Outer(Box(P(1, 9))))
        for _ in range(N):
            self.assertTrue(a == b)
            self.assertFalse(a == c)

    def test_not_implemented_and_non_bool(self):
        for _ in range(N // 10):
            # Both sides answer NotImplemented: identity decides.
            self.assertFalse(HoldsNI() == HoldsNI())
            h = HoldsNI()
            self.assertTrue(h == h)
            self.assertEqual(HoldsNum(5) == HoldsNum(2), 3)
            self.assertEqual(HoldsNum(5) == HoldsNum(5), 0)

    def test_raising(self):
        for _ in range(N // 100):
            with self.assertRaises(KeyError):
                HoldsBad() == HoldsBad()

    def test_recursion(self):
        def chain(n, base):
            r = base
            for _ in range(n):
                r = Rec(r)
            return r

        a, b = chain(50, 1), chain(50, 1)
        for _ in range(N // 100):
            self.assertTrue(a == b)
            self.assertFalse(a == chain(50, 2))
        x, y = Rec(None), Rec(None)
        x.nxt, y.nxt = x, y
        with self.assertRaises(RecursionError):
            x == y

    def test_with_store(self):
        t, u = Tracker(P(1, 1)), Tracker(P(1, 1))
        for _ in range(N):
            self.assertTrue(t.same(u))
        self.assertEqual(t.seen, N)


if __name__ == "__main__":
    unittest.main()
