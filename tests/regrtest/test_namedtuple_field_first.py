"""Named tuple field reads that compiled code takes ahead of other lanes.

A field read of a named tuple instance answers from its site's stamp
before the lanes for properties, `__slots__` members, and hooks. Each
case runs hot at a site that also sees other kinds of receivers with an
attribute of the same name, through a local and through a stack
receiver, and must agree with CPython, including after the class
changes.
"""

import threading
import unittest
from collections import namedtuple

N = 3000

P = namedtuple("P", "x y")


class Slotted:
    __slots__ = ("x", "y")

    def __init__(self, x, y):
        self.x = x
        self.y = y


class Propped:
    @property
    def x(self):
        return "prop-x"

    y = "class-y"


class Plain:
    def __init__(self):
        self.x = "plain-x"
        self.y = "plain-y"


class Loc(threading.local):
    def __init__(self):
        self.x = "local-x"
        self.y = "local-y"


class SlotSub(P):
    __slots__ = ()

    @property
    def total(self):
        return self.x + self.y


def read_local(objs):
    out = []
    for _ in range(N // len(objs)):
        out = []
        for o in objs:
            out.append((o.x, o.y))
    return out


holder = {}


def read_stack():
    out = None
    for _ in range(N):
        out = (holder["p"].x, holder["p"].y)
    return out


class NamedTupleFieldFirstTests(unittest.TestCase):
    def test_mixed_site(self):
        p = P("tx", "ty")
        objs = [p, Slotted("sx", "sy"), Propped(), Plain(), Loc(), p]
        self.assertEqual(
            read_local(objs),
            [
                ("tx", "ty"),
                ("sx", "sy"),
                ("prop-x", "class-y"),
                ("plain-x", "plain-y"),
                ("local-x", "local-y"),
                ("tx", "ty"),
            ],
        )

    def test_stack_receiver(self):
        holder["p"] = P(1, [2])
        self.assertEqual(read_stack(), (1, [2]))
        holder["p"] = Slotted("a", "b")
        self.assertEqual(read_stack(), ("a", "b"))

    def test_subclass_property_and_fields(self):
        s = SlotSub(3, 4)

        def run():
            out = None
            for _ in range(N):
                out = (s.x, s.y, s.total)
            return out

        self.assertEqual(run(), (3, 4, 7))
        with self.assertRaises(AttributeError):
            s.z = 1

    def test_field_overridden_later(self):
        class Q(P):
            pass

        q = Q("a", "b")

        def run():
            out = None
            for _ in range(N):
                out = (q.x, q.y)
            return out

        self.assertEqual(run(), ("a", "b"))
        Q.x = property(lambda self: "over")
        self.assertEqual(run(), ("over", "b"))
        del Q.x
        self.assertEqual(run(), ("a", "b"))

    def test_getattribute_added_later(self):
        class R(P):
            pass

        r = R(5, 6)

        def run():
            out = None
            for _ in range(N):
                out = (r.x, r.y)
            return out

        self.assertEqual(run(), (5, 6))
        R.__getattribute__ = lambda self, name: "hooked " + name
        self.assertEqual(run(), ("hooked x", "hooked y"))
        del R.__getattribute__
        self.assertEqual(run(), (5, 6))

    def test_fresh_instances(self):
        def run():
            total = 0
            for i in range(N):
                total += P(i, 1).x + P(1, i).y
            return total

        self.assertEqual(run(), 2 * sum(range(N)))


if __name__ == "__main__":
    unittest.main()
