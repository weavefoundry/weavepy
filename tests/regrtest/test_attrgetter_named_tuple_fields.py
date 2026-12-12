"""operator.attrgetter over named tuples in hot loops: one and several
fields, several getters and classes alternating, a class whose field
descriptor is replaced, a subclass with an instance dict, and fields
read off other objects by the same getter."""

import collections
import operator
import unittest

N = 300

P = collections.namedtuple("P", "x y z")
Q = collections.namedtuple("Q", "y x")


class Sub(P):
    pass


class Plain:
    def __init__(self, x, y):
        self.x = x
        self.y = y


class FieldTest(unittest.TestCase):
    def test_one_and_many(self):
        g1 = operator.attrgetter("z")
        g2 = operator.attrgetter("x", "y")
        g3 = operator.attrgetter("z", "x", "y")
        for i in range(N):
            p = P(i, i + 1, i + 2)
            self.assertEqual(g1(p), i + 2)
            self.assertEqual(g2(p), (i, i + 1))
            self.assertEqual(g3(p), (i + 2, i, i + 1))

    def test_classes_alternate(self):
        g = operator.attrgetter("x", "y")
        objs = [P(1, 2, 3), Q(5, 6), Plain(7, 8), Sub(9, 10, 11)]
        for _ in range(N):
            self.assertEqual([g(o) for o in objs], [(1, 2), (6, 5), (7, 8), (9, 10)])

    def test_subclass_instance_dict(self):
        g = operator.attrgetter("x")
        s = Sub(1, 2, 3)
        s.__dict__["x"] = "shadow"
        for _ in range(N):
            self.assertEqual(g(s), 1)

    def test_replaced_field(self):
        R = collections.namedtuple("R", "a b")
        g = operator.attrgetter("a", "b")
        r = R(1, 2)
        for i in range(N):
            if i == N // 2:
                R.a = property(lambda self: "prop")
            want = (1, 2) if i < N // 2 else ("prop", 2)
            self.assertEqual(g(r), want)

    def test_sorted_and_missing(self):
        ps = [P(i % 3, -i, 0) for i in range(10)]
        for _ in range(N // 3):
            out = sorted(ps, key=operator.attrgetter("x", "y"))
            self.assertEqual(out[0], P(0, -9, 0))
            with self.assertRaises(AttributeError):
                operator.attrgetter("w")(ps[0])
            with self.assertRaises(AttributeError):
                operator.attrgetter("x", "w")(ps[0])


if __name__ == "__main__":
    unittest.main()
