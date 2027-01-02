"""`sorted(xs, key=attrgetter(name))` over plain instances whose
attributes live in their dictionaries: each item's own value, through
items of other classes, missing and deleted attributes, replaced
dictionaries, and a subclass whose property shadows the name."""

import operator
import unittest

N = 300


class P:
    def __init__(self, x, y):
        self.x = x
        self.y = y


class Q:
    def __init__(self, x):
        self.x = x


class S:
    __slots__ = ("x",)

    def __init__(self, x):
        self.x = x


class Prop(P):
    @property
    def x(self):
        return -self.y

    @x.setter
    def x(self, v):
        pass


KX = operator.attrgetter("x")


class AttrgetterSortTest(unittest.TestCase):
    def test_plain(self):
        ps = [P(i % 7, i) for i in range(20)]
        for _ in range(N):
            r = sorted(ps, key=KX)
            self.assertEqual([p.x for p in r], sorted(i % 7 for i in range(20)))
            self.assertEqual([p.y for p in r[:3]], [0, 7, 14])

    def test_mixed_classes(self):
        xs = [P(3, 0), Q(1), S(2), P(0, 1), Q(5), S(4)]
        for _ in range(N):
            self.assertEqual([v.x for v in sorted(xs, key=KX)], [0, 1, 2, 3, 4, 5])

    def test_property_subclass(self):
        xs = [P(1, 0), Prop(0, 5), P(2, 0), Prop(0, -9)]
        for _ in range(N):
            self.assertEqual([KX(v) for v in sorted(xs, key=KX)], [-5, 1, 2, 9])

    def test_missing_and_deleted(self):
        a, b, c = P(1, 0), P(2, 0), P(3, 0)
        del b.x
        for _ in range(N // 10):
            with self.assertRaises(AttributeError):
                sorted([a, b, c], key=KX)
        b.x = 0
        self.assertEqual([v.x for v in sorted([a, b, c], key=KX)], [0, 1, 3])

    def test_replaced_dict(self):
        a, b, c = P(5, 0), P(2, 0), P(3, 0)
        b.__dict__ = {"y": 1, "x": 9}
        c.__dict__["x"] = -1
        for _ in range(N):
            self.assertEqual([v.x for v in sorted([a, b, c], key=KX)], [-1, 5, 9])

    def test_extra_attributes(self):
        ps = [P(i, 0) for i in range(5)]
        ps[2].z = 1
        ps[3].__dict__.clear()
        ps[3].x = 10
        for _ in range(N):
            self.assertEqual([v.x for v in sorted(ps, key=KX)], [0, 1, 2, 4, 10])

    def test_reverse_and_min(self):
        ps = [P(i % 5, i) for i in range(10)]
        for _ in range(N):
            r = sorted(ps, key=KX, reverse=True)
            self.assertEqual([p.y for p in r[:2]], [4, 9])
            self.assertEqual(min(ps, key=KX).y, 0)
            self.assertEqual(max(ps, key=KX).y, 4)


if __name__ == "__main__":
    unittest.main()
