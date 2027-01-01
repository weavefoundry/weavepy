"""``obj.prop(x)`` where prop is a property: its getter's value is called,
for getters of every shape, and a change of either is heard."""

import gc
import sys
import unittest
import weakref

ROUNDS = 400


def double(x):
    return x * 2


class Shapes:
    def __init__(self, k=1):
        self.k = k
        self._fn = double
        self._made = None
        self.reads = 0

    @property
    def leaf(self):
        return self._fn

    @property
    def closure(self):
        def run(x):
            return self.k + x

        return run

    @property
    def nested(self):
        k = self.k

        def outer():
            def inner(x):
                return (self.k, k, x)

            return inner

        return outer()

    @property
    def looped(self):
        out = []
        for i in range(3):
            out.append(i * self.k)
        return out.__getitem__

    @property
    def cached(self):
        if self._made is None:
            self._made = lambda x: (x, self.k)
        return self._made

    @property
    def counting(self):
        self.reads += 1
        return self._fn

    @property
    def caught(self):
        try:
            raise KeyError(self.k)
        except KeyError as e:
            args = e.args
        return lambda x: (args, x)

    @property
    def a_class(self):
        return Shapes

    @property
    def method(self):
        return self.plain

    def plain(self, x):
        return (self.k, x)

    @property
    def raising(self):
        raise ValueError(self.k)

    @property
    def missing(self):
        return self.no_such_name

    @property
    def generator(self):
        yield self.k

    @property
    def squares(self):
        return [self.k * i for i in range(3)].index


class Other(Shapes):
    @property
    def closure(self):
        return lambda x: ("other", self.k, x)


class Slotted:
    __slots__ = ("k",)

    def __init__(self, k):
        self.k = k

    @property
    def closure(self):
        def run(x):
            return ("slotted", self.k, x)

        return run


class Hooked(Shapes):
    def __getattr__(self, name):
        return lambda *a: (name, a)


class Calls(unittest.TestCase):
    def test_every_shape(self):
        s = Shapes(4)
        for i in range(ROUNDS):
            self.assertEqual(s.leaf(i), i * 2)
            self.assertEqual(s.closure(i), 4 + i)
            self.assertEqual(s.nested(i), (4, 4, i))
            self.assertEqual(s.looped(2), 8)
            self.assertEqual(s.cached(i), (i, 4))
            self.assertEqual(s.caught(i), ((4,), i))
            self.assertEqual(s.a_class(i).k, i)
            self.assertEqual(s.method(i), (4, i))
            self.assertEqual(s.squares(8), 2)
            self.assertEqual(s.counting(i), i * 2)
        self.assertEqual(s.reads, ROUNDS)

    def test_reads(self):
        s = Shapes(4)
        for i in range(ROUNDS):
            f = s.closure
            g = s.nested
            h = s.caught
            self.assertEqual((f(i), g(i), h(i)), (4 + i, (4, 4, i), ((4,), i)))
            self.assertIsNot(f, s.closure)
            self.assertEqual(getattr(s, "closure")(i), 4 + i)
            self.assertEqual(list(s.generator), [4])

    def test_several_classes_at_one_site(self):
        objs = [Shapes(1), Other(2), Slotted(3), Hooked(4)]
        want = [6, ("other", 2, 5), ("slotted", 3, 5), 9]
        for _ in range(ROUNDS):
            self.assertEqual([o.closure(5) for o in objs], want)
            got = []
            for o in objs:
                f = o.closure
                got.append(f(5))
            self.assertEqual(got, want)

    def test_keywords_and_stars(self):
        s = Shapes(4)
        for i in range(ROUNDS):
            self.assertEqual(s.closure(x=i), 4 + i)
            self.assertEqual(s.closure(*(i,)), 4 + i)
            self.assertEqual(s.closure(**{"x": i}), 4 + i)

    def test_errors(self):
        s = Shapes(4)
        h = Hooked(5)
        for _ in range(ROUNDS):
            with self.assertRaises(ValueError) as cm:
                s.raising(1)
            self.assertEqual(cm.exception.args, (4,))
            with self.assertRaisesRegex(AttributeError, "no_such_name"):
                s.missing(1)
            with self.assertRaises(TypeError):
                s.closure()
            self.assertEqual(h.missing(1), ("no_such_name", (1,)))
            self.assertEqual(h.nothing(1), ("nothing", (1,)))

    def test_frames_of_a_raise(self):
        s = Shapes(4)
        for _ in range(ROUNDS):
            try:
                s.raising(1)
            except ValueError as e:
                tb = e.__traceback__
                self.assertEqual(tb.tb_frame.f_code.co_name, self.NAME)
                tb = tb.tb_next
                self.assertEqual(tb.tb_frame.f_code.co_name, "raising")
                self.assertIsNone(tb.tb_next)

    NAME = "test_frames_of_a_raise"

    def test_changes_heard(self):
        class C:
            def __init__(self):
                self.k = 1

            @property
            def p(self):
                return lambda x: (self.k, x)

        c = C()

        def call(x):
            return c.p(x)

        def read(x):
            f = c.p
            return f(x)

        for how in (call, read):
            for _ in range(ROUNDS):
                self.assertEqual(how(3), (1, 3))
            kept = C.p
            C.p = property(lambda self: lambda x: ("new", self.k, x))
            for _ in range(ROUNDS):
                self.assertEqual(how(3), ("new", 1, 3))
            C.p = lambda self, x: ("method", x)
            for _ in range(ROUNDS):
                self.assertEqual(how(3), ("method", 3))
            C.p = kept
            for _ in range(ROUNDS):
                self.assertEqual(how(3), (1, 3))
            code = kept.fget.__code__

            def swap(self):
                return lambda x: ("swapped", self.k, x)

            kept.fget.__code__ = swap.__code__
            for _ in range(ROUNDS):
                self.assertEqual(how(3), ("swapped", 1, 3))
            kept.fget.__code__ = code

    def test_reinitialized_property(self):
        class C:
            p = property(lambda self: lambda x: ("first", x))

        c = C()
        for _ in range(ROUNDS):
            self.assertEqual(c.p(1), ("first", 1))
        C.__dict__["p"].__init__(lambda self: lambda x: ("second", x))
        for _ in range(ROUNDS):
            self.assertEqual(c.p(1), ("second", 1))

    def test_temporary_receivers(self):
        gone = []

        class T(Shapes):
            def __del__(self):
                gone.append(self.k)

        for i in range(ROUNDS):
            self.assertEqual(T(i).leaf(2), 4)
            self.assertEqual(T(i).closure(2), i + 2)
        gc.collect()
        self.assertEqual(len(gone), 2 * ROUNDS)

    def test_nothing_kept(self):
        refs = []

        def make(i):
            s = Shapes(i)
            refs.append(weakref.ref(s))
            s.closure(1)
            s.nested(1)
            f = s.closure
            return f(1)

        for i in range(ROUNDS):
            self.assertEqual(make(i), i + 1)
        gc.collect()
        self.assertEqual([r for r in refs if r() is not None], [])

    def test_deep(self):
        class D:
            def __init__(self, n):
                self.n = n

            @property
            def down(self):
                n = self.n
                if n == 0:
                    return lambda x: x
                inner = D(n - 1).down
                return lambda x: inner(x) + n

        for _ in range(20):
            self.assertEqual(D(20).down(0), 210)
        d = D(10**6)
        limit = sys.getrecursionlimit()
        sys.setrecursionlimit(300)
        try:
            self.assertRaises(RecursionError, lambda: d.down(0))
        finally:
            sys.setrecursionlimit(limit)


if __name__ == "__main__":
    unittest.main()
