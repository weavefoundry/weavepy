"""Comparison methods that compare two tuples they build on the spot.

`return (self.x, self.y) < (o.x, o.y)` (and the one- and three-item
forms, as `dataclass(order=True)` writes them, and the same with two
list literals) compares the items without building either sequence once
the method is hot. Every operator,
mixed numbers, strings, items that can't be ordered, expressions and
walrus stores inside the tuples, and the sorts and searches that call
these methods must all keep CPython's results.
"""

import dataclasses
import unittest


class P:
    __slots__ = ("x", "y")

    def __init__(self, x, y):
        self.x = x
        self.y = y

    def __lt__(self, o):
        return (self.x, self.y) < (o.x, o.y)

    def __le__(self, o):
        return (self.x, self.y) <= (o.x, o.y)

    def __eq__(self, o):
        return (self.x, self.y) == (o.x, o.y)

    def __ne__(self, o):
        return (self.x, self.y) != (o.x, o.y)

    def __gt__(self, o):
        return (self.x, self.y) > (o.x, o.y)

    def __ge__(self, o):
        return (self.x, self.y) >= (o.x, o.y)

    __hash__ = None


class Neg:
    def __init__(self, x, y):
        self.x = x
        self.y = y

    def __lt__(self, o):
        return (self.x, -self.y) < (o.x, -o.y)


class Locals:
    def __init__(self, x, y):
        self.x = x
        self.y = y

    def __lt__(self, o):
        x, y = self.x, self.y
        return (x, y) < (o.x, o.y)


class Walrus:
    def __init__(self, x, y):
        self.x = x
        self.y = y

    def __lt__(self, o):
        return (self.x, (z := o.y)) < (o.x, z - self.y)


class One:
    def __init__(self, x):
        self.x = x

    def __lt__(self, o):
        return (self.x,) < (o.x,)


class Three:
    def __init__(self, x, y, z):
        self.x = x
        self.y = y
        self.z = z

    def __lt__(self, o):
        return (self.x, self.y, self.z) < (o.x, o.y, o.z)

    def __eq__(self, o):
        return (self.x, self.y, self.z) == (o.x, o.y, o.z)

    __hash__ = None


class Lists:
    def __init__(self, p, q):
        self.p = p
        self.q = q

    def __lt__(self, o):
        return [self.p, self.q] < [o.p, o.q]

    def __le__(self, o):
        return [self.p] <= [o.p]

    def __eq__(self, o):
        return [self.p, self.q, 0] == [o.p, o.q, 0]

    __hash__ = None


class Mixed:
    def __init__(self, p, q):
        self.p = p
        self.q = q

    def __lt__(self, o):
        return [self.p, self.q] < (o.p, o.q)


@dataclasses.dataclass(order=True)
class DC3:
    x: int
    y: object
    z: float


OPS = ("__lt__", "__le__", "__eq__", "__ne__", "__gt__", "__ge__")
VALUES = [1, 2, 2.0, 1.5, -1, 2**70, True, False, None, "a", "b", "ab"]


def table():
    out = []
    for a in VALUES:
        for b in VALUES[:5]:
            for c in VALUES:
                for d in VALUES[:5]:
                    p, q = P(a, b), P(c, d)
                    for op in OPS:
                        try:
                            out.append(getattr(p, op)(q))
                        except TypeError:
                            out.append("TypeError")
    return out


def expected():
    out = []
    for a in VALUES:
        for b in VALUES[:5]:
            for c in VALUES:
                for d in VALUES[:5]:
                    s, t = (a, b), (c, d)
                    for op in (
                        lambda: s < t,
                        lambda: s <= t,
                        lambda: s == t,
                        lambda: s != t,
                        lambda: s > t,
                        lambda: s >= t,
                    ):
                        try:
                            out.append(op())
                        except TypeError:
                            out.append("TypeError")
    return out


class PairCompareTests(unittest.TestCase):
    def test_operator_table(self):
        want = expected()
        for _ in range(3):
            self.assertEqual(table(), want)

    def test_sorts(self):
        data = [(i * 7 % 11, i * 5 % 3) for i in range(300)]
        for cls in (P, Neg, Locals):
            objs = [cls(x, y) for x, y in data]
            for _ in range(20):
                got = [(o.x, o.y) for o in sorted(objs)]
            key = (lambda p: (p[0], -p[1])) if cls is Neg else None
            self.assertEqual(got, sorted(data, key=key))
            m = min(objs)
            self.assertEqual((m.x, m.y), min(data, key=key))

    def test_one_and_three_items(self):
        data = [(i * 7 % 11, i * 5 % 3, i % 2 * 0.5) for i in range(300)]
        threes = [Three(*t) for t in data]
        ones = [One(t[0]) for t in data]
        dcs = [DC3(*t) for t in data]
        for _ in range(20):
            got = [(o.x, o.y, o.z) for o in sorted(threes)]
            got1 = [o.x for o in sorted(ones)]
            got2 = [dataclasses.astuple(o) for o in sorted(dcs)]
        self.assertEqual(got, sorted(data))
        self.assertEqual(got1, sorted(t[0] for t in data))
        self.assertEqual(got2, sorted(data))
        a, b = Three(1, 2, 3), Three(1, 2, 3.0)
        c, d = DC3(1, "a", 2.0), DC3(1, 2, 2.0)
        for _ in range(500):
            self.assertTrue(a == b)
            self.assertFalse(a < b)
            self.assertTrue(Three(1, 2, 3) < Three(1, 2, 4))
            self.assertFalse(c == d)
            self.assertTrue(DC3(1, "a", 2.0) <= c)
            with self.assertRaises(TypeError):
                c < d

    def test_list_literals(self):
        data = [(i * 7 % 11, i * 5 % 3) for i in range(300)]
        objs = [Lists(*t) for t in data]
        for _ in range(20):
            got = [(o.p, o.q) for o in sorted(objs)]
        self.assertEqual(got, sorted(data))
        a, b = Lists(1, "x"), Lists(1, 2)
        for _ in range(500):
            self.assertTrue(Lists(1, 2) <= Lists(1, 0))
            self.assertTrue(Lists(1, 2.0) == Lists(1, 2))
            self.assertFalse(a == b)
            with self.assertRaises(TypeError):
                a < b
            with self.assertRaises(TypeError):
                Mixed(1, 2) < Mixed(1, 3)

    def test_walrus_store_between(self):
        objs = [Walrus(i % 4, i % 3) for i in range(200)]
        for _ in range(50):
            got = [objs[i] < objs[i + 1] for i in range(199)]
        want = [
            (a.x, b.y) < (b.x, b.y - a.y) for a, b in zip(objs, objs[1:])
        ]
        self.assertEqual(got, want)

    def test_strings_and_same_objects(self):
        s = "x" * 3
        a, b = P(s, 1), P("xxx", 2)
        for _ in range(500):
            self.assertTrue(a < b)
            self.assertFalse(a == b)
            self.assertTrue(a == P(s, 1))

    def test_unorderable_items(self):
        a, b = P(1, "a"), P(1, 2)
        for _ in range(500):
            self.assertFalse(a == b)
            with self.assertRaises(TypeError):
                a < b
        o = object()
        c, d = P(o, 1), P(o, 2)
        e = P(object(), 1)
        for _ in range(500):
            self.assertTrue(c < d)
            with self.assertRaises(TypeError):
                c < e

    def test_nested_instances(self):
        inner = [P(i % 3, i % 2) for i in range(50)]
        outer = [P(inner[i], i) for i in range(50)]
        for _ in range(20):
            got = [(o.x.x, o.x.y, o.y) for o in sorted(outer)]
        self.assertEqual(got, sorted((i % 3, i % 2, i) for i in range(50)))


if __name__ == "__main__":
    unittest.main()
