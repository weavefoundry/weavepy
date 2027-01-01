"""Decorators of every kind of callee.

``@deco`` above a definition is a call whose one argument takes the place a
method's ``self`` has, whatever the decorator is: a function, a bound method,
an object with ``__call__``, a partial, a class, or a built-in.
"""

import functools
import gc
import sys
import unittest
import weakref

ROUNDS = 400


def same(f):
    return f


def two(a, f):
    return a, f


def three(a, f=None, *, k=5):
    return a, f, k


def busy(a, f):
    out = []
    for i in range(3):
        out.append((i, a))
    return out, f


def lazily(a, f):
    yield a
    yield f


class Kept:
    last = None

    def __call__(self, f):
        return "called", f

    def method(self, f):
        return self, f

    def storing(self, f):
        self.last = f
        return f

    def steps(self, f):
        yield self
        yield f

    def raising(self, f):
        raise ValueError(f.__name__)

    @classmethod
    def of_class(cls, f):
        return cls, f

    @staticmethod
    def static(f):
        return "static", f


class Plain:
    def __init__(self, f):
        self.f = f


class Refusing:
    def __init__(self, f):
        raise KeyError(f.__name__)


class Slotted:
    __slots__ = ("f",)

    def __init__(self, f):
        self.f = f


class Counting(type):
    made = 0

    def __call__(cls, *args):
        Counting.made += 1
        return super().__call__(*args)


class Counted(metaclass=Counting):
    def __init__(self, f):
        self.f = f


def rounds(check):
    for _ in range(ROUNDS):
        check()


class Callees(unittest.TestCase):
    def check_pair(self, deco, first):
        def once():
            @deco
            def g(x):
                return x

            self.assertIsInstance(g, tuple)
            self.assertEqual(g[0], first)
            self.assertEqual(g[1].__name__, "g")
            self.assertEqual(g[1](3), 3)

        rounds(once)

    def test_bound_methods(self):
        k = Kept()
        self.check_pair(k.method, k)
        self.check_pair(k.of_class, Kept)
        self.check_pair(Kept.of_class, Kept)
        self.check_pair(Kept.static, "static")

    def test_method_looked_up_in_place(self):
        k = Kept()

        def once():
            @k.storing
            def g():
                return 7

            self.assertIs(k.last, g)
            self.assertEqual(g(), 7)

        rounds(once)

    def test_objects(self):
        self.check_pair(Kept(), "called")

    def test_partials(self):
        self.check_pair(functools.partial(two, 1), 1)
        k = Kept()
        self.check_pair(functools.partial(k.method), k)
        self.check_pair(functools.partial(functools.partial(two, 4)), 4)

        def once():
            @functools.partial(three, 2, k=9)
            def g():
                pass

            self.assertEqual((g[0], g[1].__name__, g[2]), (2, "g", 9))

            @functools.partial(two, f=3)
            def h():
                pass

            self.assertEqual((h[0].__name__, h[1]), ("h", 3))

        rounds(once)

    def test_bodies_that_loop(self):
        def once():
            @functools.partial(busy, 6)
            def g():
                pass

            self.assertEqual(g[0], [(0, 6), (1, 6), (2, 6)])

        rounds(once)

    def test_generator_functions(self):
        k = Kept()

        def once():
            @k.steps
            def g():
                pass

            a, b = g
            self.assertIs(a, k)
            self.assertEqual(b.__name__, "g")

            @functools.partial(lazily, 8)
            def h():
                pass

            a, b = h
            self.assertEqual((a, b.__name__), (8, "h"))

        rounds(once)

    def test_classes(self):
        for cls in (Plain, Slotted, Counted):
            with self.subTest(cls=cls):
                before = Counting.made

                def once():
                    @cls
                    def g(x):
                        return x + 1

                    self.assertIs(type(g), cls)
                    self.assertEqual(g.f(1), 2)

                rounds(once)
                made = Counting.made - before
                self.assertEqual(made, ROUNDS if cls is Counted else 0)

    def test_builtins(self):
        kept = []

        def once():
            @kept.append
            def g():
                pass

            self.assertIsNone(g)

            @type
            def h():
                pass

            self.assertEqual(h.__name__, "function")

            @id
            def i():
                pass

            self.assertIsInstance(i, int)

            @repr
            class C:
                pass

            self.assertIn("C", C)

        rounds(once)
        self.assertEqual(len(kept), ROUNDS)
        self.assertEqual({f.__name__ for f in kept}, {"g"})

    def test_one_site_every_kind(self):
        k = Kept()
        kinds = [
            (same, "function"),
            (k.method, "tuple"),
            (k, "tuple"),
            (Plain, "Plain"),
            (functools.partial(two, 1), "tuple"),
            (property, "property"),
            (staticmethod, "staticmethod"),
            (classmethod, "classmethod"),
            (Counted, "Counted"),
            (str, "str"),
            ([].append, "NoneType"),
        ]
        for i in range(ROUNDS):
            deco, name = kinds[i % len(kinds)]

            @deco
            def g():
                pass

            self.assertEqual(type(g).__name__, name)
        for deco, name in kinds:
            for i in range(60):

                @deco
                def g():
                    pass

                self.assertEqual(type(g).__name__, name)

    def test_errors(self):
        k = Kept()

        def raised(deco, exc):
            try:

                @deco
                def g():
                    pass

            except exc as e:
                return e.args
            self.fail("nothing raised")

        def once():
            self.assertEqual(raised(k.raising, ValueError), ("g",))
            self.assertEqual(raised(Refusing, KeyError), ("g",))
            raised(5, TypeError)
            raised(len, TypeError)
            raised(int, TypeError)
            raised(functools.partial(two, 1, 2), TypeError)
            raised(functools.partial(two), TypeError)
            raised(object(), TypeError)

        rounds(once)

    def test_trace_of_the_raise(self):
        k = Kept()
        for _ in range(ROUNDS):
            try:

                @k.raising
                def g():
                    pass

            except ValueError as e:
                names = []
                tb = e.__traceback__
                while tb is not None:
                    names.append(tb.tb_frame.f_code.co_name)
                    tb = tb.tb_next
                self.assertEqual(names, ["test_trace_of_the_raise", "raising"])

    def test_nothing_kept(self):
        k = Kept()

        def made(deco):
            @deco
            def g():
                pass

            return weakref.ref(g[1])

        for deco in (k.method, k, functools.partial(two, 1)):
            refs = [made(deco) for _ in range(ROUNDS)]
            gc.collect()
            self.assertEqual([r for r in refs if r() is not None], [])

    @unittest.skipUnless(hasattr(sys, "getrefcount"), "needs counts")
    def test_counts_even(self):
        k = Kept()
        deco = k.method
        part = functools.partial(two, k)
        before = sys.getrefcount(k)
        for d in (deco, k, part):
            for _ in range(ROUNDS):

                @d
                def g():
                    pass

        del g
        self.assertLessEqual(abs(sys.getrefcount(k) - before), 2)


class Descriptors(unittest.TestCase):
    def test_property(self):
        def once():
            class C:
                @property
                def plain(self):
                    return 1

                @property
                def told(self):
                    "What it is."
                    return 2

                @told.setter
                def told(self, v):
                    self.v = v

            c = C()
            self.assertEqual((c.plain, c.told), (1, 2))
            c.told = 4
            self.assertEqual(c.v, 4)
            self.assertIsNone(C.plain.__doc__)
            self.assertEqual(C.told.__doc__, "What it is.")
            self.assertEqual(C.plain.__name__, "plain")
            self.assertEqual(C.plain.fget.__name__, "plain")
            self.assertRaises(AttributeError, setattr, c, "plain", 1)

        for _ in range(60):
            once()

    def test_property_of_arguments(self):
        def get(self):
            "got"

        def bare(self):
            pass

        for _ in range(ROUNDS):
            p = property(get)
            self.assertEqual((p.fget, p.fset, p.fdel), (get, None, None))
            self.assertEqual(p.__doc__, "got")
            p = property(get, bare, None, "said")
            self.assertEqual((p.fset, p.__doc__), (bare, "said"))
            p = property(get, None, bare, None)
            self.assertEqual((p.fdel, p.__doc__), (bare, "got"))
            self.assertIsNone(property(None).__doc__)
            self.assertIsNone(property(bare).__doc__)
            self.assertEqual(property(get).getter(bare).__doc__, None)
            self.assertEqual(property(get, doc="d").getter(bare).__doc__, "d")
            with self.assertRaises(TypeError) as cm:
                property(1, 2, 3, 4, 5)
            self.assertEqual(
                str(cm.exception),
                "property() takes at most 4 arguments (5 given)",
            )
            for n in (0, 2):
                for wrapper in (staticmethod, classmethod):
                    with self.assertRaises(TypeError) as cm:
                        wrapper(*[get] * n)
                    self.assertEqual(
                        str(cm.exception),
                        f"{wrapper.__name__} expected 1 argument, got {n}",
                    )

    def test_changed_docstring(self):
        def get(self):
            "first"

        get.__doc__ = "second"
        for _ in range(ROUNDS):
            self.assertEqual(property(get).__doc__, "second")
        get.__doc__ = None
        for _ in range(ROUNDS):
            self.assertIsNone(property(get).__doc__)

    def test_method_wrappers(self):
        def f(x):
            "doc"
            return x

        for wrapper in (staticmethod, classmethod):
            for _ in range(ROUNDS):
                w = wrapper(f)
                self.assertIs(type(w), wrapper)
                self.assertIs(w.__func__, f)
                self.assertIs(w.__wrapped__, f)
                self.assertEqual(
                    (w.__name__, w.__qualname__, w.__module__, w.__doc__),
                    (f.__name__, f.__qualname__, f.__module__, "doc"),
                )
                self.assertIs(w.__name__, f.__name__)
                self.assertEqual(
                    list(vars(w)),
                    ["__module__", "__name__", "__qualname__", "__doc__"],
                )

    def test_wrapper_dicts_apart(self):
        def f():
            pass

        a, b = staticmethod(f), staticmethod(f)
        a.extra = 1
        a.__doc__ = "changed"
        self.assertNotIn("extra", vars(b))
        self.assertIsNone(b.__doc__)
        self.assertIsNone(f.__doc__)


if __name__ == "__main__":
    unittest.main()
