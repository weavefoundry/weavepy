"""Descriptors written in Python, read and stored through in hot loops.

A loop's compiled code may run a descriptor's ``__get__`` and ``__set__``
as part of itself.  Each test here runs such a loop long enough for that,
then checks what a program can see of it: values, errors and their
tracebacks, frames, object lifetimes, and what happens when a class
changes under the loop.
"""

import gc
import sys
import unittest
import weakref

N = 6000


class Typed:
    """A checked field kept in the instance's dictionary."""

    def __init__(self, kind):
        self.kind = kind

    def __set_name__(self, owner, name):
        self.name = name
        self.slot = "_" + name

    def __get__(self, obj, owner):
        if obj is None:
            return self
        return obj.__dict__[self.slot]

    def __set__(self, obj, value):
        if not isinstance(value, self.kind):
            raise TypeError(self.name)
        obj.__dict__[self.slot] = value


class Cell:
    """A field kept on the descriptor itself."""

    def __init__(self, value):
        self.value = value
        self.gets = 0
        self.sets = 0

    def __get__(self, obj, owner):
        self.gets += 1
        return self.value

    def __set__(self, obj, value):
        self.sets += 1
        self.value = value
        return "ignored"


class Backed:
    """A field kept in a plain attribute of the instance."""

    def __get__(self, obj, owner):
        return obj.raw * 2

    def __set__(self, obj, value):
        obj.raw = value


class Values(unittest.TestCase):
    def test_typed(self):
        class P:
            x = Typed(int)
            y = Typed(float)

            def __init__(self, x, y):
                self.x = x
                self.y = y

        def run(p, n):
            total = 0
            for i in range(n):
                p.x = i
                total += p.x
                p.y = i * 0.5
                total += p.y
            return total

        p = P(0, 0.0)
        self.assertEqual(run(p, N), sum(i + i * 0.5 for i in range(N)))
        self.assertEqual(p.__dict__, {"_x": N - 1, "_y": (N - 1) * 0.5})
        self.assertIsInstance(P.x, Typed)

    def test_kept_on_the_descriptor(self):
        cell = Cell(0)

        class P:
            v = cell

        def run(a, b, n):
            for i in range(n):
                a.v = i
                b.v += 2
            return a.v

        self.assertEqual(run(P(), P(), N), N + 1)
        self.assertEqual((cell.gets, cell.sets), (N + 1, 2 * N))

    def test_objects_on_the_stack(self):
        class P:
            v = Backed()

        def run(ps, n):
            total = 0
            for i in range(n):
                ps[i & 1].v = i
                total += ps[i & 1].v - ps[i & 1].raw
            return total

        self.assertEqual(run([P(), P()], N), sum(range(N)))

    def test_augmented_and_chained(self):
        class P:
            v = Backed()
            w = Backed()

        def run(p, n):
            p.v = p.w = 0
            for i in range(n):
                p.v = p.w = i
                p.v += p.w
            return p.v, p.w

        self.assertEqual(run(P(), N), (8 * (N - 1), 8 * (N - 1)))

    def test_the_owner_argument(self):
        class Owner:
            def __get__(self, obj, owner):
                return owner

            def __set__(self, obj, value):
                raise AttributeError

        class A:
            o = Owner()

        class B(A):
            pass

        def run(xs, n):
            seen = 0
            for i in range(n):
                x = xs[i % len(xs)]
                if x.o is type(x):
                    seen += 1
            return seen

        self.assertEqual(run([A()], N), N)
        self.assertEqual(run([A(), B()], N), N)

    def test_rebinding_the_parameters(self):
        class Odd:
            def __get__(self, obj, owner):
                self = owner
                obj = [self]
                owner = obj
                return len(owner)

            def __set__(self, obj, value):
                self = value
                obj = self + 1
                value = obj
                out.append(value)

        class P:
            v = Odd()

        out = []

        def run(p, n):
            total = 0
            for i in range(n):
                p.v = i
                total += p.v
            return total

        self.assertEqual(run(P(), N), N)
        self.assertEqual(out, list(range(1, N + 1)))

    def test_a_property_that_reads_one(self):
        class P:
            v = Backed()

            @property
            def twice(self):
                return self.v + self.v

        def run(p, n):
            total = 0
            for i in range(n):
                p.v = i
                total += p.twice
            return total

        self.assertEqual(run(P(), N), 4 * sum(range(N)))


class SetInConstructors(unittest.TestCase):
    """Stores through setters in a body that is itself run in line."""

    def test_descriptors(self):
        class P:
            x = Typed(int)
            y = Typed(str)

            def __init__(self, x, y):
                self.x = x
                self.y = y

            @classmethod
            def make(cls, x):
                return cls(x, "y")

        def run(n):
            total = 0
            for i in range(n):
                p = P(i, "s")
                total += p.x + len(P.make(i).y)
            return p, total

        p, total = run(N)
        self.assertEqual(total, sum(range(N)) + N)
        self.assertEqual(p.__dict__, {"_x": N - 1, "_y": "s"})

        def bad(xs):
            made = []
            for x in xs:
                made.append(P(x, "s"))
            return made

        self.assertEqual(len(bad([1] * N)), N)
        try:
            bad([1] * 60 + [None])
        except TypeError as e:
            names, tb = [], e.__traceback__
            while tb is not None:
                names.append((tb.tb_frame.f_code.co_name, tb.tb_lineno))
                tb = tb.tb_next
        else:
            self.fail("no error")
        self.assertEqual([n for n, _ in names[1:]], ["bad", "__init__", "__set__"])
        first = P.__init__.__code__.co_firstlineno
        self.assertEqual(names[2][1], first + 1)

    def test_properties(self):
        class P:
            def __init__(self, x, y):
                self.x = x
                self.y = y

            @property
            def x(self):
                return self._x

            @x.setter
            def x(self, value):
                if value < 0:
                    raise ValueError(value)
                self._x = value

            @property
            def y(self):
                return self._y

            @y.setter
            def y(self, value):
                self._y = float(value)

            def move(self, dx):
                self.x += dx
                self.y = self.y + dx
                return self

        def run(n):
            total = 0
            for i in range(n):
                p = P(i, i)
                total += p.move(2).x
            return p, total

        p, total = run(N)
        self.assertEqual(total, sum(range(N)) + 2 * N)
        self.assertEqual((p.x, p.y), (N + 1, float(N + 1)))
        with self.assertRaises(ValueError):
            for i in range(N, -2, -1):
                P(i, 0)

    def test_subclasses_share_the_body(self):
        class Base:
            v = Backed()

            def __init__(self, v):
                self.v = v

        class Loud(Base):
            v = Cell(0)

        class Quiet(Base):
            v = None

        def run(kinds, n):
            total = 0
            for i in range(n):
                total += kinds[i % len(kinds)](i).v
            return total

        self.assertEqual(run([Base], N), 2 * sum(range(N)))
        half = sum(range(0, N, 2)), sum(range(1, N, 2))
        self.assertEqual(run([Base, Loud], N), 2 * half[0] + half[1])
        self.assertEqual(run([Quiet, Base], N), half[0] + 2 * half[1])

    def test_the_setter_changes(self):
        class P:
            v = Backed()

            def __init__(self, v):
                self.v = v

        def run(n, change):
            out = []
            for i in range(n):
                if i == n // 2:
                    change()
                out.append(P(i).raw)
            return out

        def change():
            def __set__(self, obj, value):
                obj.raw = -value

            Backed.__set__, old[0] = __set__, Backed.__set__

        old = [None]
        try:
            got = run(N, change)
        finally:
            Backed.__set__ = old[0]
        half = N // 2
        want = [i if i < half else -i for i in range(N)]
        self.assertEqual(got, want)


class Lookup(unittest.TestCase):
    def test_data_descriptor_wins_over_the_dictionary(self):
        class P:
            v = Backed()

        def run(p, n):
            total = 0
            for i in range(n):
                total += p.v
            return total

        p = P()
        p.raw = 3
        p.__dict__["v"] = 100
        self.assertEqual(run(p, N), 6 * N)

    def test_other_descriptor_yields_to_the_dictionary(self):
        class Lazy:
            calls = 0

            def __get__(self, obj, owner):
                Lazy.calls += 1
                return 1

        class P:
            v = Lazy()

        def run(p, n):
            total = 0
            for i in range(n):
                if i == n // 2:
                    p.v = 5
                total += p.v
            return total

        self.assertEqual(run(P(), N), N // 2 + 5 * (N // 2))
        self.assertEqual(Lazy.calls, N // 2)

    def test_store_only(self):
        class Sink:
            def __set__(self, obj, value):
                obj.__dict__["v"] = value + 1

        class P:
            v = Sink()

        def run(p, n):
            total = 0
            for i in range(n):
                p.v = i
                total += p.v
            return total

        self.assertEqual(run(P(), N), sum(range(1, N + 1)))

    def test_a_hook_for_missing_attributes(self):
        class Shy:
            def __get__(self, obj, owner):
                if obj.hide:
                    raise AttributeError("v")
                return 1

            def __set__(self, obj, value):
                pass

        class P:
            v = Shy()
            hide = False

            def __getattr__(self, name):
                return 10

        def run(p, n):
            total = 0
            for i in range(n):
                p.hide = i % 3 == 0
                total += p.v
            return total

        self.assertEqual(run(P(), N), 10 * (N // 3) + (N - N // 3))


class Changes(unittest.TestCase):
    def loop(self, p, n, at, change):
        out = []
        for i in range(n):
            if i == at:
                change()
            p.v = i
            out.append(p.v)
        return out

    def expect(self, first, second):
        half = N // 2
        return [first(i) for i in range(half)] + [second(i) for i in range(half, N)]

    def test_the_method_replaced(self):
        class D(Backed):
            __get__ = Backed.__get__
            __set__ = Backed.__set__

        class P:
            v = D()

        def change():
            D.__get__ = lambda self, obj, owner: obj.raw + 1

        got = self.loop(P(), N, N // 2, change)
        self.assertEqual(got, self.expect(lambda i: 2 * i, lambda i: i + 1))

    def test_the_code_replaced(self):
        class D:
            def __get__(self, obj, owner):
                return obj.raw * 2

            def __set__(self, obj, value):
                obj.raw = value

        def other(self, obj, value):
            obj.raw = -value

        class P:
            v = D()

        def change():
            D.__set__.__code__ = other.__code__

        got = self.loop(P(), N, N // 2, change)
        self.assertEqual(got, self.expect(lambda i: 2 * i, lambda i: -2 * i))

    def test_the_descriptor_replaced(self):
        class P:
            v = Backed()

        def change():
            P.v = Cell(None)

        got = self.loop(P(), N, N // 2, change)
        self.assertEqual(got, self.expect(lambda i: 2 * i, lambda i: i))

    def test_the_descriptor_removed(self):
        class P:
            v = Backed()

        def change():
            del P.v

        got = self.loop(P(), N, N // 2, change)
        self.assertEqual(got, self.expect(lambda i: 2 * i, lambda i: i))

    def test_the_descriptors_class_reassigned(self):
        class Plus(Backed):
            def __get__(self, obj, owner):
                return obj.raw + 1

        d = Backed()

        class P:
            v = d

        def change():
            d.__class__ = Plus

        got = self.loop(P(), N, N // 2, change)
        self.assertEqual(got, self.expect(lambda i: 2 * i, lambda i: i + 1))

    def test_no_longer_a_data_descriptor(self):
        class D:
            def __get__(self, obj, owner):
                return obj.raw * 2

            def __set__(self, obj, value):
                obj.raw = value

        class P:
            v = D()

        p = P()

        def change():
            del D.__set__

        got = self.loop(p, N, N // 2, change)
        self.assertEqual(got, self.expect(lambda i: 2 * i, lambda i: i))
        self.assertEqual(p.raw, N // 2 - 1)

    def test_the_descriptor_removes_itself(self):
        died = []

        class Once:
            def __init__(self):
                self.left = N // 2

            def __get__(self, obj, owner):
                return self.finish(owner) + self.left

            def finish(self, owner):
                self.left -= 1
                if not self.left:
                    del owner.v
                    gc.collect()
                return 0

            def __set__(self, obj, value):
                pass

            def __del__(self):
                died.append(self.left)

        class P:
            v = Once()

        def run(p, n):
            total = 0
            try:
                for i in range(n):
                    total += p.v
            except AttributeError:
                return total, i
            return total, n

        half = N // 2
        self.assertEqual(run(P(), N), (sum(range(half)), half))
        gc.collect()
        self.assertEqual(died, [0])


class Errors(unittest.TestCase):
    def test_raised_in_set(self):
        class P:
            x = Typed(int)

        def run(p, xs):
            done = 0
            for x in xs:
                p.x = x
                done += p.x
            return done

        p = P()
        self.assertEqual(run(p, [1] * N), N)
        try:
            run(p, [2] * 50 + ["no"])
        except TypeError as e:
            names = []
            tb = e.__traceback__
            while tb is not None:
                names.append(tb.tb_frame.f_code.co_name)
                tb = tb.tb_next
            inner = e.__traceback__.tb_next.tb_next.tb_frame.f_locals
            self.assertEqual(e.args, ("x",))
        else:
            self.fail("no error")
        self.assertEqual(names, ["test_raised_in_set", "run", "__set__"])
        self.assertEqual(sorted(inner), ["obj", "self", "value"])
        self.assertIs(inner["obj"], p)
        self.assertEqual(inner["value"], "no")
        self.assertEqual(p.x, 2)

    def test_raised_in_get(self):
        class P:
            x = Typed(int)

        def run(ps):
            total = 0
            for p in ps:
                total += p.x
            return total

        p = P()
        p.x = 4
        self.assertEqual(run([p] * N), 4 * N)
        try:
            run([p] * 40 + [P()])
        except KeyError as e:
            frame = e.__traceback__.tb_next.tb_next.tb_frame
            self.assertEqual(e.args, ("_x",))
            self.assertEqual(frame.f_code.co_name, "__get__")
            self.assertIs(frame.f_locals["owner"], P)
            self.assertIs(frame.f_locals["self"], P.__dict__["x"])
        else:
            self.fail("no error")

    def test_caught_every_time(self):
        class P:
            x = Typed(int)

        def run(p, n):
            bad = 0
            for i in range(n):
                try:
                    p.x = i if i % 4 else None
                except TypeError:
                    bad += 1
            return bad

        self.assertEqual(run(P(), N), N // 4)

    def test_recursion(self):
        class Loop:
            def __get__(self, obj, owner):
                return obj.v

            def __set__(self, obj, value):
                obj.v = value

        class P:
            v = Loop()

        def read(p, n):
            bad = 0
            for _ in range(n):
                try:
                    p.v
                except RecursionError:
                    bad += 1
            return bad

        def store(p, n):
            bad = 0
            for _ in range(n):
                try:
                    p.v = 1
                except RecursionError:
                    bad += 1
            return bad

        self.assertEqual(read(P(), 30), 30)
        self.assertEqual(store(P(), 30), 30)


class Frames(unittest.TestCase):
    def test_the_callers_frame(self):
        class Spy:
            def __get__(self, obj, owner):
                if obj.look:
                    f = sys._getframe()
                    seen.append((f.f_code.co_name, f.f_back.f_code.co_name))
                    seen.append(sorted(f.f_locals))
                return 1

            def __set__(self, obj, value):
                if obj.look:
                    f = sys._getframe(1)
                    seen.append((f.f_code.co_name, f.f_locals["i"], value))

        class P:
            v = Spy()
            look = False

        seen = []

        def run(p, n):
            total = 0
            for i in range(n):
                if i == n - 1:
                    p.look = True
                p.v = i
                total += p.v
            return total

        self.assertEqual(run(P(), N), N)
        self.assertEqual(
            seen,
            [
                ("run", N - 1, N - 1),
                ("__get__", "run"),
                ["f", "obj", "owner", "seen", "self"],
            ],
        )


class Lifetimes(unittest.TestCase):
    def test_values_are_released(self):
        class V:
            pass

        class P:
            v = Typed(V)

        def run(p, n):
            refs = []
            for i in range(n):
                x = V()
                refs.append(weakref.ref(x))
                p.v = x
                x = p.v
            return refs

        p = P()
        refs = run(p, N)
        gc.collect()
        self.assertEqual(sum(r() is not None for r in refs), 1)
        self.assertIs(refs[-1](), p.v)

    def test_the_descriptor_and_its_class_are_released(self):
        def make():
            class P:
                v = Backed()

            def run(p, n):
                total = 0
                for i in range(n):
                    p.v = i
                    total += p.v
                return total

            total = run(P(), N)
            return total, weakref.ref(P), weakref.ref(P.__dict__["v"])

        total, cls, descr = make()
        self.assertEqual(total, 2 * sum(range(N)))
        for _ in range(3):
            gc.collect()
        self.assertIsNone(cls())
        self.assertIsNone(descr())

    def test_reference_counts(self):
        class P:
            v = Backed()

        def run(p, x, n):
            for _ in range(n):
                p.v = x
                p.v

        class X:
            def __mul__(self, other):
                return None

        p, x, d = P(), X(), P.__dict__["v"]
        run(p, x, N)
        before = [sys.getrefcount(o) for o in (p, x, d, P)]
        run(p, x, N)
        self.assertEqual([sys.getrefcount(o) for o in (p, x, d, P)], before)


if __name__ == "__main__":
    unittest.main()
