"""Named tuple fields read off the stack (a global's field, a call's
result's, a subscript's) in loops: plain fields, a subclass that shadows a
field with a property or overrides `__getattribute__`, a class whose field
descriptor is replaced, and a mix of named tuple classes at one site."""

import collections
import unittest

N = 400
P = collections.namedtuple("P", "x y")
Q = collections.namedtuple("Q", "y x")


class PS(P):
    __slots__ = ()

    @property
    def y(self):
        return "prop"


class PG(P):
    __slots__ = ()

    def __getattribute__(self, name):
        if name == "x":
            return "hooked"
        return super().__getattribute__(name)


p = P(1, 2)
ps = PS(3, 4)
pg = PG(5, 6)


def make(i):
    return P(i, -i)


class StackReadTest(unittest.TestCase):
    def test_global_and_call_results(self):
        t = 0
        for i in range(N):
            t += p.x + p.y + make(i).y + [p][0].x
        self.assertEqual(t, N * 3 + N * 1 - sum(range(N)))

    def test_shadowed_and_hooked(self):
        for _ in range(N):
            self.assertEqual(ps.y, "prop")
            self.assertEqual(ps.x, 3)
            self.assertEqual(pg.x, "hooked")
            self.assertEqual(pg.y, 6)

    def test_mixed_classes_at_one_site(self):
        objs = [P(1, 2), Q(3, 4), PS(5, 6), P(7, 8)]
        got = []
        for _ in range(N // 4):
            for o in objs:
                got.append([o][0].y)
        self.assertEqual(got[:4], [2, 3, "prop", 8])
        self.assertEqual(len(got), N)

    def test_replaced_descriptor(self):
        R = collections.namedtuple("R", "a b")
        r = R(1, 2)
        seen = []
        for i in range(N):
            if i == N // 2:
                R.a = property(lambda self: "new")
            seen.append([r][0].a)
        self.assertEqual(seen[0], 1)
        self.assertEqual(seen[-1], "new")
        self.assertEqual(seen.count(1), N // 2)


if __name__ == "__main__":
    unittest.main()
