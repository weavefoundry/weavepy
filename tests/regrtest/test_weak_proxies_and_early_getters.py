"""Weak proxies as native code sees them, and getters that return early."""
import operator
import unittest
import weakref

N = 300


class Thing:
    kind = "thing"

    def __init__(self, v):
        self.v = v

    def get(self, d=0):
        return self.v + d

    def __len__(self):
        return self.v

    def __bool__(self):
        return self.v > 0

    def __getitem__(self, i):
        if i >= self.v:
            raise IndexError(i)
        return i * 2

    def __contains__(self, x):
        return x == self.v

    def __add__(self, o):
        return self.v + o

    def __iadd__(self, o):
        self.v += o
        return self

    def __str__(self):
        return "str %d" % self.v

    def __call__(self, *a):
        return self.v, a

    @property
    def twice(self):
        return self.v * 2


class Proxies(unittest.TestCase):
    def test_reads(self):
        o = Thing(5)
        p = weakref.proxy(o)

        def f():
            r = None
            for i in range(N):
                r = (p.v, p.kind, p.get(), p.get(d=i), p.twice, len(p),
                     p[2], 5 in p, p + 1, str(p), bool(p))
            return r
        self.assertEqual(f(), (5, "thing", 5, 4 + N, 10, 5, 4, True, 6,
                               "str 5", True))
        self.assertEqual(list(p), [0, 2, 4, 6, 8])

    def test_what_it_is(self):
        o = Thing(5)
        p = weakref.proxy(o)

        def f():
            r = None
            for i in range(N):
                r = (isinstance(p, Thing), isinstance(p, int),
                     isinstance(p, (int, Thing)), type(p) is Thing,
                     p.__class__ is Thing, callable(p),
                     hasattr(p, "v"), hasattr(p, "w"),
                     getattr(p, "w", 3))
            return r
        self.assertEqual(f(), (True, False, True, False, True, True, True,
                               False, 3))
        self.assertIs(type(p), weakref.CallableProxyType)
        self.assertEqual(p.__dict__, {"v": 5})
        self.assertEqual(p.__doc__, Thing.__doc__)
        self.assertEqual(p.__module__, Thing.__module__)
        with self.assertRaises(TypeError):
            hash(p)

    def test_stores(self):
        o = Thing(5)
        p = weakref.proxy(o)

        def f():
            for i in range(N):
                p.v = i
                p.w = -i
        f()
        self.assertEqual((o.v, o.w), (N - 1, 1 - N))
        del p.w
        self.assertFalse(hasattr(o, "w"))
        p += 1
        self.assertEqual(o.v, N)

    def test_dead(self):
        o = Thing(5)
        p = weakref.proxy(o)

        def f(n):
            r = 0
            for i in range(n):
                r = p.v
            return r
        self.assertEqual(f(N), 5)
        del o
        for g in (lambda: f(1), lambda: p.get(), lambda: len(p),
                  lambda: p[0], lambda: p + 1, lambda: str(p),
                  lambda: isinstance(p, Thing), lambda: setattr(p, "v", 1),
                  lambda: p.__class__, lambda: bool(p), lambda: 1 in p,
                  lambda: hasattr(p, "v"), lambda: getattr(p, "v", 1)):
            with self.assertRaises(ReferenceError):
                g()
        self.assertIn("weakproxy", repr(p).lower())

    def test_kept_by_the_method_it_runs(self):
        class C:
            def drop(self):
                holder.clear()
                return self.name
        c = C()
        c.name = "kept"
        holder = [c]
        p = weakref.proxy(c)
        del c
        self.assertEqual(p.drop(), "kept")
        with self.assertRaises(ReferenceError):
            p.name

    def test_through_operator(self):
        o = Thing(5)
        p = weakref.proxy(o)
        self.assertEqual(operator.attrgetter("v", "twice")(p), (5, 10))
        self.assertEqual(operator.methodcaller("get", 2)(p), 7)
        self.assertEqual([x for x in map(operator.itemgetter(1), [p] * 3)],
                         [2, 2, 2])
        self.assertEqual(p(1, 2), (5, (1, 2)))


class Lazy:
    def __init__(self, v):
        self._v = None
        self.v0 = v
        self.made = 0

    @property
    def value(self):
        if self._v is None:
            self.made += 1
            self._v = self.v0 * 2
        return self._v

    @property
    def name(self):
        if not self.v0:
            return "none"
        if self.v0 > 100:
            raise ValueError(self.v0)
        return "n%d" % self.v0

    def depth(self, k=0):
        if k:
            return self.depth(k - 1) + 1
        return self.v0


class LazySlots:
    __slots__ = ("_v", "v0", "made", "__weakref__")
    __init__ = Lazy.__init__
    value = Lazy.value
    name = Lazy.name
    depth = Lazy.depth


class Getters(unittest.TestCase):
    def test_lazy(self):
        for cls in Lazy, LazySlots:
            with self.subTest(cls=cls.__name__):
                o = cls(4)

                def f(n):
                    t = 0
                    for i in range(n):
                        t += o.value
                    return t
                self.assertEqual(f(N), 8 * N)
                self.assertEqual(o.made, 1)
                o._v = None
                self.assertEqual(f(N), 8 * N)
                self.assertEqual(o.made, 2)
                o._v = 0
                self.assertEqual(f(N), 0)
                self.assertEqual(o.made, 2)
                del o._v
                with self.assertRaises(AttributeError):
                    f(1)

    def test_either_way(self):
        for cls in Lazy, LazySlots:
            xs = [cls(i % 3) for i in range(N)]
            self.assertEqual([x.name for x in xs],
                             ["none", "n1", "n2"] * (N // 3))
            xs[N // 2].v0 = 101
            got = []
            names = []
            try:
                for x in xs:
                    got.append(x.name)
            except ValueError as e:
                self.assertEqual(e.args, (101,))
                tb = e.__traceback__
                while tb:
                    names.append(tb.tb_frame.f_code.co_name)
                    tb = tb.tb_next
            self.assertEqual(names, ["test_either_way", "name"])
            self.assertEqual(len(got), N // 2)

    def test_calls(self):
        o = Lazy(3)
        self.assertEqual([o.depth() for i in range(N)], [3] * N)
        self.assertEqual([o.depth(i % 4) for i in range(N)],
                         [3, 4, 5, 6] * (N // 4))

    def test_getter_replaced(self):
        class C(Lazy):
            pass
        o = C(4)

        def f(n):
            r = None
            for i in range(n):
                r = o.value
            return r
        self.assertEqual(f(N), 8)
        C.value = property(lambda s: "new")
        self.assertEqual(f(N), "new")
        C.value = 5
        self.assertEqual(f(N), 5)
        o.value = 6
        self.assertEqual(f(N), 6)

    def test_functions_with_early_returns(self):
        def clamp(x, lo, hi):
            if x < lo:
                return lo
            if x > hi:
                return hi
            return x

        def first(xs, default=None):
            if not xs:
                return default
            return xs[0]
        got = []
        for i in range(N):
            got.append(clamp(i, 10, 20))
        self.assertEqual(got, [min(max(i, 10), 20) for i in range(N)])
        self.assertEqual([first(x) for x in ([], [1], (), "ab") * N],
                         [None, 1, None, "a"] * N)
        self.assertEqual([first([], default=i) for i in range(N)],
                         list(range(N)))
        with self.assertRaises(TypeError):
            for i in range(N):
                clamp("a" if i == N - 1 else i, 10, 20)


if __name__ == "__main__":
    unittest.main()
