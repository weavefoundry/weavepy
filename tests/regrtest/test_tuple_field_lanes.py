"""Named tuple fields read in compiled code from a global, a local and an
inlined method's `self` (the field's stamp ahead of the class memo),
across a class redefinition, a subclass that overrides a field with a
property, and a subclass whose instances have a dict; and `OrderedDict`
native methods called with computed arguments (through the method load
and the call site's native lane), including a shadowing instance
attribute and a missing key."""

import unittest
from collections import OrderedDict, namedtuple

N = 3000

P = namedtuple("P", "x y")
p = P(3, 4)


class Pt(P):
    __slots__ = ()

    def norm(self):
        return self.x * self.x + self.y * self.y


class Swapped(P):
    __slots__ = ()

    @property
    def x(self):
        return self[1]


class WithDict(P):
    pass


def read_global(n):
    t = 0
    for _ in range(n):
        t += p.x + p.y
    return t


def read_local(q, n):
    t = 0
    for _ in range(n):
        t += q.x - q.y
    return t


class TupleFieldLaneTests(unittest.TestCase):
    def test_global(self):
        global p
        self.assertEqual(read_global(N), 7 * N)
        p = P(10, 20)
        self.assertEqual(read_global(N), 30 * N)
        p = Swapped(1, 2)
        self.assertEqual(read_global(N), 4 * N)
        p = P(3, 4)

    def test_local(self):
        self.assertEqual(read_local(P(5, 2), N), 3 * N)
        self.assertEqual(read_local(Swapped(5, 2), N), 0)
        w = WithDict(5, 2)
        w.extra = 1
        self.assertEqual(read_local(w, N), 3 * N)

    def test_many_classes(self):
        Q = namedtuple("Q", "y x")
        rows = [P(1, 2), Q(1, 2), Swapped(1, 2), Pt(1, 2)] * 50
        for _ in range(N // 100):
            self.assertEqual([r.x for r in rows], [1, 2, 2, 1] * 50)

    def test_inlined_self(self):
        pt = Pt(3, 4)
        t = 0
        for _ in range(N):
            t += pt.norm()
        self.assertEqual(t, 25 * N)

    def test_redefined_class(self):
        global P
        old = P
        try:
            for fields, want in (("x y", 1), ("y x", 2)):
                P = namedtuple("P", fields)
                q = P(1, 2)
                self.assertEqual(read_local(q, N) // N, want - (3 - want))
        finally:
            P = old


class OdictComputedArgTests(unittest.TestCase):
    def test_move_to_end(self):
        o = OrderedDict((i, i) for i in range(10))
        for i in range(N):
            o.move_to_end(i % 10)
        self.assertEqual(list(o), list(range(10)))
        for i in range(N):
            o.move_to_end(i % 10, last=(i % 2 == 0))
        self.assertEqual(len(o), 10)
        with self.assertRaises(KeyError):
            for i in range(N):
                o.move_to_end(i % 11)

    def test_pop_and_popitem(self):
        o = OrderedDict()
        for i in range(N):
            o[i % 7] = i
            if len(o) > 5:
                o.pop(next(iter(o)) + 0)
        self.assertEqual(len(o), 5)
        while o:
            o.popitem(not len(o) % 2)
        with self.assertRaises(KeyError):
            o.popitem()

    def test_shadowed_method(self):
        class Sub(OrderedDict):
            pass

        s = Sub((i, i) for i in range(5))
        calls = []
        for i in range(N):
            if i == N // 2:
                s.move_to_end = lambda k: calls.append(k)
            s.move_to_end(i % 5)
        self.assertEqual(len(calls), N - N // 2)
        self.assertEqual(calls[0], (N // 2) % 5)


if __name__ == "__main__":
    unittest.main()
