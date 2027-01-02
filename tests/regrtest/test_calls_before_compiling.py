"""Calls of closures, of methods that use super(), and by keyword, from the
first run of a call site on: what each parameter takes, whose cells a body
reads, what replacing defaults or code does, errors, recursion, generators,
and when what a call held is released."""

import gc
import sys
import traceback
import types
import unittest
import weakref

# Enough for a site to go through every state it has before native code
# replaces it, and for that code to run, too.
ROUNDS = 600


def counter(start):
    total = start

    def add(n, scale=1):
        nonlocal total
        total = total + n * scale
        return total

    def read():
        return total

    return add, read


def both(a, b=2, *, c=3, d=4):
    parts = [a, b]
    parts.append(c)
    parts.append(d)
    return parts


def named(first, second, third=30):
    out = (first, second, third)
    return out


class Base:
    def __init__(self, name):
        self.name = name
        self.log = []

    def visit(self, x, twice=False):
        self.log.append(x)
        if twice:
            self.log.append(x)
        return len(self.log)


class Derived(Base):
    def __init__(self, name, extra=None):
        super().__init__(name)
        self.extra = extra

    def visit(self, x, twice=False):
        n = super().visit(x, twice=twice)
        return -n


class Tracked:
    alive = 0

    def __init__(self):
        type(self).alive += 1

    def __del__(self):
        type(self).alive -= 1


class ClosuresTest(unittest.TestCase):
    def test_cells_are_the_functions_own(self):
        add1, read1 = counter(0)
        add2, read2 = counter(1000)
        for i in range(ROUNDS):
            f = add1 if i % 2 else add2
            f(1)
        self.assertEqual(read1(), ROUNDS // 2)
        self.assertEqual(read2(), 1000 + ROUNDS // 2)

    def test_defaults_and_names(self):
        add, read = counter(0)
        for i in range(ROUNDS):
            add(1)
            add(1, 2)
            add(1, scale=3)
            add(scale=4, n=1)
        self.assertEqual(read(), ROUNDS * 10)

    def test_fresh_closures_at_one_site(self):
        got = []
        for i in range(ROUNDS):
            def inner(x, y=i):
                z = x + i
                return z, y
            got.append(inner(1))
            got.append(inner(x=2))
        self.assertEqual(got[:4], [(1, 0), (2, 0), (2, 1), (3, 1)])
        self.assertEqual(got[-1], (ROUNDS + 1, ROUNDS - 1))

    def test_unset_cell(self):
        def outer(define):
            def inner(x):
                y = x
                return y + later
            if define:
                later = 5
            try:
                return inner(1)
            except NameError as e:
                return str(e)

        for i in range(ROUNDS):
            r = outer(i % 3 != 0)
            if i % 3:
                self.assertEqual(r, 6)
            else:
                self.assertIn("later", r)

    def test_cells_of_its_own(self):
        def maker(a, b=2):
            def inner():
                return a, b
            a = a + 1
            return inner

        for i in range(ROUNDS):
            self.assertEqual(maker(i)(), (i + 1, 2))
            self.assertEqual(maker(a=i, b=3)(), (i + 1, 3))
            self.assertEqual(maker(i, b=4)(), (i + 1, 4))

    def test_code_with_a_closure_it_has_no_use_for(self):
        x = 1

        def one(a):
            b = a
            return b + x

        def two(a):
            b = a
            return b - x

        def plain(a):
            b = a
            return b * 10

        for i in range(ROUNDS):
            if i == ROUNDS // 3:
                one.__code__ = two.__code__
            r = one(5)
            self.assertEqual(r, 6 if i < ROUNDS // 3 else 4)
        with self.assertRaises(ValueError):
            one.__code__ = plain.__code__
        f = types.FunctionType(two.__code__, globals(), "f", None,
                               (types.CellType(100),))
        for i in range(ROUNDS):
            g = f if i % 2 else one
            self.assertEqual(g(5), -95 if i % 2 else 4)


class SuperTest(unittest.TestCase):
    def test_methods_and_constructors(self):
        for i in range(ROUNDS):
            d = Derived("x", extra=i)
            self.assertEqual((d.name, d.extra), ("x", i))
            self.assertEqual(d.visit(1), -1)
            self.assertEqual(d.visit(2, True), -3)
            self.assertEqual(d.visit(x=3, twice=True), -5)
            self.assertEqual(d.log, [1, 2, 2, 3, 3])

    def test_class_cell(self):
        class A:
            def who(self, n):
                k = n
                return __class__, k

        class B(A):
            pass

        for i in range(ROUNDS):
            self.assertEqual((B() if i % 2 else A()).who(i), (A, i))


class KeywordsTest(unittest.TestCase):
    def test_every_binding(self):
        for i in range(ROUNDS):
            self.assertEqual(both(1), [1, 2, 3, 4])
            self.assertEqual(both(1, c=9), [1, 2, 9, 4])
            self.assertEqual(both(1, d=9), [1, 2, 3, 9])
            self.assertEqual(both(1, d=8, c=9), [1, 2, 9, 8])
            self.assertEqual(both(b=7, a=i), [i, 7, 3, 4])
            self.assertEqual(both(1, 5, d=i), [1, 5, 3, i])
            self.assertEqual(named(1, second=2), (1, 2, 30))
            self.assertEqual(named(third=1, second=2, first=3), (3, 2, 1))

    def test_one_site_many_callees(self):
        def rev(second, first):
            r = [first, second]
            return r

        def more(first=0, second=0, *, extra=7):
            r = [first, second, extra]
            return r

        def loose(**kw):
            r = list(kw.items())
            return r

        want = [
            (named, (1, 2, 30)),
            (rev, [1, 2]),
            (more, [1, 2, 7]),
            (loose, [("first", 1), ("second", 2)]),
        ]
        for i in range(ROUNDS):
            f, r = want[i % 4]
            self.assertEqual(f(first=1, second=2), r)

    def test_errors(self):
        def bad(i):
            if i % 4 == 0:
                return both(1, e=5)
            if i % 4 == 1:
                return both(1, a=5)
            if i % 4 == 2:
                return named(first=1)
            return named(1, 2, c=3)

        texts = ("unexpected keyword argument 'e'",
                 "multiple values for argument 'a'",
                 "missing 1 required positional argument: 'second'",
                 "unexpected keyword argument 'c'")
        for i in range(ROUNDS):
            with self.assertRaises(TypeError) as cm:
                bad(i)
            self.assertIn(texts[i % 4], str(cm.exception))

    def test_replaced_defaults(self):
        def f(a, b=2, *, c=3):
            r = (a, b, c)
            return r

        got = []
        for i in range(ROUNDS):
            if i == ROUNDS // 3:
                f.__defaults__ = (20,)
            elif i == ROUNDS // 2:
                f.__kwdefaults__ = {"c": 30}
            elif i == ROUNDS - 2:
                f.__defaults__ = None
            try:
                got.append(f(a=1))
            except TypeError:
                got.append(None)
            got.append(f(1, c=5, b=6))
        self.assertEqual(got[0], (1, 2, 3))
        self.assertEqual(got[2 * (ROUNDS // 3)], (1, 20, 3))
        self.assertEqual(got[2 * (ROUNDS // 2)], (1, 20, 30))
        self.assertEqual(got[-2:], [None, (1, 6, 5)])
        self.assertEqual(set(got[1::2]), {(1, 6, 5)})

    def test_replaced_code(self):
        def f(a, b=2):
            r = (a, b)
            return r

        def g(b, a=3):
            r = (a, b)
            return r

        for i in range(ROUNDS):
            if i == ROUNDS // 2:
                f.__code__ = g.__code__
            self.assertEqual(f(a=1, b=5), (1, 5))
            self.assertEqual(f(7), (7, 2) if i < ROUNDS // 2 else (2, 7))

    def test_a_function_without_its_defaults(self):
        def f(a, b=2):
            r = (a, b)
            return r

        bare = types.FunctionType(f.__code__, globals())
        for i in range(ROUNDS):
            h = bare if i % 5 == 4 else f
            if h is f:
                self.assertEqual(h(a=1), (1, 2))
            else:
                with self.assertRaises(TypeError):
                    h(a=1)

    def test_bound_methods(self):
        b = Base("b")
        v = b.visit
        for i in range(ROUNDS):
            b.log.clear()
            self.assertEqual(v(1, twice=True), 2)
            self.assertEqual(b.visit(x=5), 3)
            self.assertEqual(Base.visit(b, 5, twice=True), 5)
            self.assertEqual(Base.visit(self=b, x=6), 6)


class Shape:
    def __init__(self, w):
        self.w = w

    @property
    def double(self):
        parts = []
        parts.append(self.w)
        parts.append(self.w)
        return sum(parts)

    @property
    def quad(self):
        n = 0
        for _ in range(2):
            n += self.double
        return n

    @property
    def missing(self):
        for _ in ():
            pass
        return self.nothing

    @property
    def deep(self):
        n = self.w
        for _ in ():
            pass
        return n + self.deep


class Patient(Shape):
    def __getattr__(self, name):
        return "no " + name


class Cube(Shape):
    @property
    def double(self):
        r = super().double
        for _ in ():
            pass
        return r + 1


class PropertiesTest(unittest.TestCase):
    def test_getters(self):
        shapes = [Shape(1), Cube(2), Patient(3)]
        for i in range(ROUNDS):
            s = shapes[i % 3]
            self.assertEqual(s.double, (2, 5, 6)[i % 3])
            self.assertEqual(s.quad, (4, 10, 12)[i % 3])
            self.assertEqual(shapes[0].double + shapes[0].quad, 6)

    def test_receivers_nothing_else_holds(self):
        class Kept(Tracked):
            alive = 0

            @property
            def size(self):
                n = type(self).alive
                for _ in ():
                    pass
                return n

        for i in range(ROUNDS):
            self.assertEqual(Kept().size, 1)
            self.assertEqual(Kept.alive, 0)

    def test_errors(self):
        for i in range(ROUNDS):
            with self.assertRaises(AttributeError) as cm:
                Shape(1).missing
            self.assertEqual(cm.exception.name, "nothing")
            self.assertEqual(Patient(1).missing, "no nothing")
        for i in range(3):
            with self.assertRaises(RecursionError):
                Shape(1).deep
        self.assertEqual(Shape(4).quad, 16)

    def test_replaced_getters(self):
        class P:
            @property
            def v(self):
                r = [1]
                r.append(2)
                return r

            def other(self):
                r = [3]
                r.append(4)
                return r

        p = P()
        for i in range(ROUNDS):
            if i == ROUNDS // 3:
                P.v = property(P.other)
            elif i == ROUNDS // 2:
                P.other.__code__ = (lambda self: [5, 6]).__code__
            want = ([1, 2] if i < ROUNDS // 3
                    else [3, 4] if i < ROUNDS // 2 else [5, 6])
            self.assertEqual(p.v, want)


class IteratorsTest(unittest.TestCase):
    def test_loops_over_what_they_change(self):
        for i in range(ROUNDS):
            xs = [1, 2, 3]
            got = []
            for x in xs:
                got.append(x)
                if x < 3:
                    xs.append(x + 3)
            self.assertEqual(got, [1, 2, 3, 4, 5])
            for held in ({1: 2}, {1}):
                with self.assertRaises(RuntimeError):
                    for k in held:
                        if type(held) is dict:
                            held[k + 1] = 0
                        else:
                            held.add(k + 1)

    def test_containers_nothing_else_holds(self):
        for i in range(ROUNDS):
            n = 0
            for t in [Tracked()]:
                n += Tracked.alive
            for t in (Tracked(),):
                n += Tracked.alive
            del t
            self.assertEqual(Tracked.alive, 0)
            self.assertEqual(n, 2)
            self.assertEqual([k for k in {i: 1, "a": 2}], [i, "a"])
            self.assertEqual([k for k in {i}], [i])


class WhatCallsKeepTest(unittest.TestCase):
    def test_generators(self):
        k = 3

        def gen(n, step=1):
            for i in range(n):
                yield i * step + k

        for i in range(ROUNDS):
            self.assertEqual(list(gen(2)), [3, 4])
            self.assertEqual(list(gen(n=2, step=5)), [3, 8])
            self.assertEqual(list(gen(2, step=6)), [3, 9])

    def test_release(self):
        k = []

        def use(a, b=None):
            c = a
            k.append(type(c).alive)
            return None

        for i in range(ROUNDS):
            use(Tracked())
            self.assertEqual(Tracked.alive, 0)
            use(a=Tracked())
            self.assertEqual(Tracked.alive, 0)
            use(Tracked(), b=Tracked())
            self.assertEqual(Tracked.alive, 0)
        self.assertEqual(k[:6], [1, 1, 2, 1, 1, 2])

    def test_a_callee_that_dies_in_its_call(self):
        refs = []

        def make(i):
            def inner(x, y=None):
                z = (x, i)
                return z
            refs.append(weakref.ref(inner))
            return inner

        for i in range(ROUNDS):
            self.assertEqual(make(i)(1), (1, i))
            self.assertEqual(make(i)(x=2), (2, i))
        gc.collect()
        self.assertEqual([r for r in refs if r() is not None], [])

    def test_recursion(self):
        def down(n, acc=0):
            m = n - 1
            if m < 0:
                return acc
            return down(m, acc=acc + 1)

        def forever(n, k=0):
            m = n + 1
            return forever(m, k=m)

        for i in range(ROUNDS // 10):
            self.assertEqual(down(50), 50)
            self.assertEqual(down(n=50, acc=1), 51)
        for i in range(3):
            with self.assertRaises(RecursionError):
                forever(0)
        self.assertEqual(down(20), 20)

    def test_frames_and_tracebacks(self):
        def inner(x, y=0):
            names = []
            f = sys._getframe()
            while f is not None and len(names) < 3:
                names.append(f.f_code.co_name)
                f = f.f_back
            if x == 2:
                raise ValueError(x)
            return names, sorted(locals())

        def outer(i):
            a = inner(x=i % 3)
            return a

        for i in range(ROUNDS):
            if i % 3 == 2:
                try:
                    outer(i)
                except ValueError as e:
                    tb = traceback.extract_tb(e.__traceback__)
                    self.assertEqual([t.name for t in tb],
                                     ["test_frames_and_tracebacks", "outer",
                                      "inner"])
                else:
                    self.fail("nothing raised")
            else:
                names, held = outer(i)
                self.assertEqual(names, ["inner", "outer",
                                         "test_frames_and_tracebacks"])
                self.assertEqual(held, ["f", "names", "x", "y"])


if __name__ == "__main__":
    unittest.main()
