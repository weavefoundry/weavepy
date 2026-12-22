"""A method that returns a value it read from what its own store displaces.

The value must be the one read before the store, alive, and owned once by
the caller, whichever tier evaluates the method.
"""

import sys
import unittest


class Obj:
    def __init__(self, n):
        self.n = n


def fresh(kind, n):
    if kind == "str":
        return "s%d" % n
    if kind == "list":
        return [n]
    if kind == "big":
        return 10**30 + n
    if kind == "float":
        return n + 0.5
    return Obj(n)


def number(kind, v):
    if kind == "str":
        return int(v[1:])
    if kind == "list":
        return v[0]
    if kind == "big":
        return v - 10**30
    if kind == "float":
        return int(v)
    return v.n


KINDS = "str", "list", "big", "float", "obj"
FORMS = tuple, list


def chain(form, kind, n):
    link = None
    for i in range(n, 0, -1):
        link = form((fresh(kind, i), link))
    return link


class Walk:
    def __init__(self, link):
        self.link = link

    def __iter__(self):
        return self

    def __next__(self):
        link = self.link
        if link is None:
            raise StopIteration
        value, self.link = link
        return value


class WalkIndex(Walk):
    def __next__(self):
        link = self.link
        if link is None:
            raise StopIteration
        value = link[0]
        self.link = link[1]
        return value


class WalkDirect(Walk):
    def __next__(self):
        if self.link is None:
            raise StopIteration
        value, self.link = self.link
        return value


class WalkSlots:
    __slots__ = ("link",)

    def __init__(self, link):
        self.link = link

    __iter__ = Walk.__iter__
    __next__ = Walk.__next__


class Swap:
    def __init__(self, x):
        self.x = x

    def swap(self, new):
        old = self.x
        self.x = new
        return old

    def swap_pair(self, new):
        old, self.x = self.x, new
        return old

    def __call__(self, new):
        old = self.x
        self.x = new
        return old

    def __getitem__(self, new):
        old = self.x
        self.x = new
        return old

    def __add__(self, new):
        old = self.x
        self.x = new
        return old

    def keep(self, new):
        self.x = new
        return new

    def drop(self):
        old = self.x
        self.x = None
        return old


class SwapSlots(Swap):
    __slots__ = ()


class Grow:
    """The store adds an attribute, which may move the others."""

    def __init__(self, x):
        self.x = x

    def __call__(self, new):
        x = self.x
        self.y = new
        return x


class Fields:
    def __init__(self, x):
        self.a = [x]
        a = self.a
        self.a = None
        self.b = a


class Pair:
    def __init__(self, x):
        self.pair = [x], (x, x)
        a, b = self.pair
        self.pair = None
        self.a = a
        self.b = b
        self.c = self.b[0]
        self.b = 0


class Many:
    def __init__(self, x):
        self.a = (x,)
        a = self.a
        self.b = 1
        self.c = 2
        self.d = 3
        self.e = 4
        self.f = 5
        self.g = 6
        self.h = 7
        self.i = 8
        self.j = 9
        self.k = a


class DisplacedResultTest(unittest.TestCase):
    N = 40
    ROUNDS = 90

    def check(self, kind, got, want):
        self.assertEqual([number(kind, v) for v in got], want)
        # Each item has the same owners (the list, and what counts it).
        counts = {sys.getrefcount(v) for v in got}
        self.assertEqual(len(counts), 1, counts)

    def walk(self, cls, step):
        want = list(range(1, self.N + 1))
        for kind in KINDS:
            for form in FORMS:
                for _ in range(self.ROUNDS):
                    got = step(cls(chain(form, kind, self.N)))
                    junk = [fresh(kind, i) for i in range(self.N)]
                    self.check(kind, got, want)
                    del junk

    def test_walk_list(self):
        for cls in Walk, WalkIndex, WalkDirect, WalkSlots:
            self.walk(cls, list)

    def test_walk_for(self):
        def step(it):
            out = []
            for v in it:
                out.append(v)
            return out

        for cls in Walk, WalkIndex, WalkDirect, WalkSlots:
            self.walk(cls, step)

    def test_walk_next(self):
        def step(it):
            return [next(it) for _ in range(self.N)]

        def step_default(it):
            out = []
            while (v := next(it, None)) is not None:
                out.append(v)
            return out

        for cls in Walk, WalkIndex, WalkDirect, WalkSlots:
            self.walk(cls, step)
            self.walk(cls, step_default)

    def test_walk_dunder(self):
        def step(it):
            return [it.__next__() for _ in range(self.N)]

        for cls in Walk, WalkIndex, WalkDirect, WalkSlots:
            self.walk(cls, step)

    def test_shared_links(self):
        # Two walks over one chain: the second one's steps release it.
        for kind in KINDS:
            for form in FORMS:
                for _ in range(self.ROUNDS):
                    link = chain(form, kind, self.N)
                    a, b = Walk(link), Walk(link)
                    del link
                    one, two = list(a), list(b)
                    self.assertTrue(all(x is y for x, y in zip(one, two)))
                    self.assertEqual(len(one), self.N)
                    del one
                    self.check(kind, two, list(range(1, self.N + 1)))

    def swaps(self, call, last=None):
        for cls in Swap, SwapSlots:
            for kind in KINDS:
                s = cls(fresh(kind, 0))
                for _ in range(self.ROUNDS // 10):
                    got = [call(s, fresh(kind, i)) for i in range(1, 301)]
                    self.assertEqual(
                        [number(kind, v) for v in got[1:]], list(range(1, 300))
                    )
                    self.assertEqual(number(kind, s.x), 300)
                    counts = {sys.getrefcount(v) for v in got}
                    self.assertEqual(len(counts), 1, counts)

    def test_swap_method(self):
        self.swaps(lambda s, v: s.swap(v))
        self.swaps(lambda s, v: s.swap_pair(v))

    def test_swap_dunders(self):
        self.swaps(lambda s, v: s(v))
        self.swaps(lambda s, v: s[v])
        self.swaps(lambda s, v: s + v)

    def test_swap_callback(self):
        for kind in KINDS:
            s = Swap(fresh(kind, 0))
            for _ in range(self.ROUNDS // 10):
                new = [fresh(kind, i) for i in range(1, 301)]
                got = list(map(s, new))
                self.assertTrue(all(a is b for a, b in zip(got[1:], new)))
                got = list(map(s.swap, new))
                self.assertTrue(all(a is b for a, b in zip(got[1:], new)))
                self.assertIs(s.x, new[-1])

    def test_keep_and_drop(self):
        for kind in KINDS:
            s = Swap(None)
            for i in range(2000):
                self.assertEqual(number(kind, s.keep(fresh(kind, i))), i)
                self.assertEqual(number(kind, s.drop()), i)
                self.assertIsNone(s.x)

    def test_grow(self):
        for kind in KINDS:
            for i in range(2000):
                g = Grow(fresh(kind, i))
                self.assertEqual(number(kind, g(i)), i)
                self.assertEqual(g.y, i)

    def test_init(self):
        for i in range(2000):
            f = Fields(i)
            self.assertIsNone(f.a)
            self.assertEqual(f.b, [i])
            p = Pair(i)
            self.assertIsNone(p.pair)
            self.assertEqual((p.a, p.b, p.c), ([i], 0, i))
            m = Many(i)
            self.assertEqual((m.a, m.k), ((i,), (i,)))
            self.assertIs(m.a, m.k)


if __name__ == "__main__":
    unittest.main()
