"""getattr, hasattr and setattr with a name in a variable, in hot loops.

Compiled code remembers where a class's instances keep a name and goes
straight there.  Each test warms that memory up, then changes something it
depends on, or asks about an object it doesn't fit.
"""

import gc
import unittest
import weakref

N = 4000


def read(xs, name, n):
    out = None
    for i in range(n):
        out = getattr(xs[i % len(xs)], name)
    return out


def read_or(xs, name, default, n):
    out = []
    for i in range(n):
        out.append(getattr(xs[i % len(xs)], name, default))
    return out


def has(xs, name, n):
    count = 0
    for i in range(n):
        if hasattr(xs[i % len(xs)], name):
            count += 1
    return count


def store(xs, name, values):
    k = len(xs)
    for i, v in enumerate(values):
        setattr(xs[i % k], name, v)


def small_read(x, name):
    return getattr(x, name)


def small_store(x, name, value):
    setattr(x, name, value)


def small_has(x, name):
    return hasattr(x, name)


class Plain:
    pass


class Slotted:
    __slots__ = ("a", "b", "__weakref__")


class TestReads(unittest.TestCase):
    def test_fields(self):
        class P:
            def __init__(self):
                self.a = 1
                self.b = "two"
                self.a_name_longer_than_sixteen_bytes = 3

        p = P()
        for name in ("a", "b", "a_name_longer_than_sixteen_bytes"):
            self.assertEqual(read([p], name, N), p.__dict__[name])
            self.assertEqual(has([p], name, N), N)
            self.assertEqual(set(read_or([p], name, None, N)), {p.__dict__[name]})
        with self.assertRaisesRegex(AttributeError, "'P' object has no attribute 'c'"):
            read([p], "c", N)

    def test_slots(self):
        s = Slotted()
        s.a = 5
        self.assertEqual(read([s], "a", N), 5)
        self.assertEqual(has([s], "a", N), N)
        self.assertEqual(has([s], "b", N), 0)
        self.assertEqual(read_or([s], "b", 9, N), [9] * N)
        with self.assertRaises(AttributeError):
            read([s], "b", N)
        s.b = 6
        self.assertEqual(read_or([s], "b", 9, N), [6] * N)
        del s.a
        self.assertEqual(read_or([s], "a", 9, N), [9] * N)

    def test_missing(self):
        class P:
            def __init__(self, full):
                self.a = 1
                if full:
                    self.b = 2

        long, short = P(True), P(False)
        self.assertEqual(read_or([long, short], "b", 0, N), [2, 0] * (N // 2))
        self.assertEqual(has([long, short], "b", N), N // 2)
        self.assertEqual(has([long, short], "zz", N), 0)
        short.zz = 1
        self.assertEqual(has([long, short], "zz", N), N // 2)
        self.assertEqual(read_or([long, short], "b", 0, N), [2, 0] * (N // 2))
        long.zz = 3
        self.assertEqual(read_or([long, short], "zz", 0, N), [3, 1] * (N // 2))

    def test_empty_instances(self):
        p = Plain()
        self.assertEqual(has([p], "nothing", N), 0)
        self.assertEqual(read_or([p], "nothing", 1, N), [1] * N)
        p.nothing = 2
        self.assertEqual(read_or([p], "nothing", 1, N), [2] * N)

    def test_deleted(self):
        class P:
            def __init__(self):
                self.a, self.b, self.c = 1, 2, 3

        p, q = P(), P()
        self.assertEqual(read([p, q], "b", N), 2)
        del q.a
        self.assertEqual(read_or([p, q], "a", 0, N), [1, 0] * (N // 2))
        self.assertEqual(read_or([p, q], "b", 0, N), [2] * N)
        q.a = 4
        self.assertEqual(read_or([p, q], "a", 0, N), [1, 4] * (N // 2))

    def test_class_values_and_methods(self):
        class P:
            a = 10

            def m(self):
                return self.a

        p, q = P(), P()
        q.a = 11
        self.assertEqual(read_or([p, q], "a", 0, N), [10, 11] * (N // 2))
        self.assertEqual(has([p, q], "a", N), N)
        self.assertEqual(has([p, q], "m", N), N)
        self.assertEqual(read([p, q], "m", N)(), 11)

    def test_class_changes(self):
        class P:
            def __init__(self):
                self.a = 1

        p = P()
        self.assertEqual(read([p], "a", N), 1)
        self.assertEqual(has([p], "b", N), 0)
        P.b = 5
        self.assertEqual(has([p], "b", N), N)
        self.assertEqual(read([p], "b", N), 5)
        P.a = property(lambda self: 7)
        self.assertEqual(read([p], "a", N), 7)
        del P.a, P.b
        self.assertEqual(read([p], "a", N), 1)
        self.assertEqual(has([p], "b", N), 0)
        P.__getattr__ = lambda self, name: name * 2
        self.assertEqual(read([p], "b", N), "bb")
        self.assertEqual(has([p], "b", N), N)
        self.assertEqual(read_or([p], "b", 0, N), ["bb"] * N)
        P.__getattribute__ = lambda self, name: name * 3
        self.assertEqual(read([p], "a", N), "aaa")

    def test_class_of_instance_changes(self):
        class P:
            def __init__(self):
                self.a = 1

        class Q:
            a = property(lambda self: 100)

        p = P()
        self.assertEqual(read([p], "a", N), 1)
        p.__class__ = Q
        self.assertEqual(read([p], "a", N), 100)

    def test_dictionary_in_use(self):
        class P:
            def __init__(self):
                self.a, self.b = 1, 2

        p, q = P(), P()
        self.assertEqual(read([p, q], "b", N), 2)
        q.__dict__["b"] = 3
        self.assertEqual(read_or([p, q], "b", 0, N), [2, 3] * (N // 2))
        q.__dict__ = {"b": 4}
        self.assertEqual(read_or([p, q], "b", 0, N), [2, 4] * (N // 2))
        self.assertEqual(read_or([p, q], "a", 0, N), [1, 0] * (N // 2))

    def test_other_objects(self):
        class L(list):
            pass

        x = L()
        x.a = 1
        self.assertEqual(read([x], "a", N), 1)
        self.assertEqual(has([x], "append", N), N)
        self.assertEqual(has([[], x], "a", N), N // 2)
        self.assertEqual(read([1j], "imag", N), 1.0)
        for bad in (3, None, b"a"):
            for f in (read, has):
                with self.assertRaises(TypeError):
                    f([x], bad, N)

    def test_names_that_compare_equal(self):
        class S(str):
            pass

        class P:
            def __init__(self):
                self.a = 1

        p = P()
        self.assertEqual(read([p], S("a"), N), 1)
        self.assertEqual(has([p], "".join(["a"]), N), N)
        setattr(p, S("b"), 2)
        self.assertEqual(read([p], "b", N), 2)


class TestStores(unittest.TestCase):
    def test_fields(self):
        class P:
            def __init__(self):
                self.a = self.b = 0

        p, q = P(), P()
        store([p, q], "b", range(N))
        self.assertEqual((p.b, q.b, p.a), (N - 2, N - 1, 0))
        self.assertEqual(list(p.__dict__), ["a", "b"])

    def test_new_fields_in_order(self):
        class P:
            pass

        names = ["one", "two", "three", "four"]

        def make(n):
            out = []
            for i in range(n):
                p = P()
                for name in names if i % 2 else names[::-1]:
                    setattr(p, name, i)
                out.append(p)
            return out

        for i, p in enumerate(make(N)):
            want = names if i % 2 else names[::-1]
            self.assertEqual(p.__dict__, dict.fromkeys(want, i))
            self.assertEqual(list(p.__dict__), want)

    def test_slots(self):
        s = Slotted()
        store([s], "a", range(N))
        self.assertEqual(s.a, N - 1)
        self.assertFalse(hasattr(s, "b"))
        with self.assertRaises(AttributeError):
            store([s], "c", range(N))

    def test_class_values_and_properties(self):
        class P:
            a = 1
            log = []

            @property
            def b(self):
                return self.log[-1]

            @b.setter
            def b(self, value):
                self.log.append(value)

        p = P()
        store([p], "a", range(N))
        self.assertEqual((p.a, P.a), (N - 1, 1))
        store([p], "b", range(N))
        self.assertEqual((p.b, len(P.log)), (N - 1, N))
        del P.b
        store([p], "b", range(N))
        self.assertEqual(len(P.log), N)
        self.assertEqual(p.__dict__["b"], N - 1)

    def test_hook_added(self):
        class P:
            def __init__(self):
                self.a = 0

        p = P()
        store([p], "a", range(N))
        seen = []
        P.__setattr__ = lambda self, name, value: seen.append((name, value))
        store([p], "a", [1, 2])
        self.assertEqual(seen, [("a", 1), ("a", 2)])
        self.assertEqual(p.a, N - 1)
        del P.__setattr__
        store([p], "a", [1, 2])
        self.assertEqual(p.a, 2)

    def test_values_are_released(self):
        class V:
            pass

        for make in (Plain, Slotted):
            x = make()
            refs = []

            def values(n):
                for _ in range(n):
                    v = V()
                    refs.append(weakref.ref(v))
                    yield v
                    del v

            store([x], "a", values(N))
            gc.collect()
            self.assertEqual(sum(r() is not None for r in refs), 1)
            self.assertIs(refs[-1](), x.a)

    def test_finalizers_run_at_the_store(self):
        class V:
            def __init__(self, i):
                self.i = i

            def __del__(self):
                died.append(self.i)

        died = []
        p = Plain()

        def run(n):
            for i in range(n):
                setattr(p, "field", V(i))
                if len(died) != i:
                    return i
            return n

        self.assertEqual(run(N), N)
        self.assertEqual(died, list(range(N - 1)))

    def test_cycles_are_collected(self):
        def run(n):
            refs = []
            for _ in range(n):
                p = Plain()
                setattr(p, "me", 0)
                setattr(p, "me", p)
                refs.append(weakref.ref(p))
            return refs

        refs = run(N)
        gc.collect()
        self.assertLessEqual(sum(r() is not None for r in refs), 1)


class TestInSmallFunctions(unittest.TestCase):
    def test_all(self):
        class P:
            def __init__(self):
                self.a = 0

        def run(p, n):
            total = 0
            for i in range(n):
                small_store(p, "a", i)
                total += small_read(p, "a")
                total += small_has(p, "a") + small_has(p, "b")
            return total

        self.assertEqual(run(P(), N), sum(range(N)) + N)
        s = Slotted()
        s.b = 1
        self.assertEqual(run(s, N), sum(range(N)) + 2 * N)
        with self.assertRaises(AttributeError):
            run(object(), N)

    def test_errors(self):
        class P:
            pass

        def run(x, name, n):
            bad = 0
            for _ in range(n):
                try:
                    small_read(x, name)
                except AttributeError as e:
                    bad += e.name == name and e.obj is x
            return bad

        self.assertEqual(run(P(), "gone", N), N)
        self.assertEqual(run(3, "gone", N), N)

    def test_isinstance(self):
        def small(x, kinds):
            return isinstance(x, kinds)

        class Meta(type):
            def __instancecheck__(cls, x):
                return x == 3

        class Odd(metaclass=Meta):
            pass

        def run(xs, kinds, n):
            count = 0
            for i in range(n):
                count += small(xs[i % len(xs)], kinds)
            return count

        xs = [1, "a", 2.0, Plain()]
        self.assertEqual(run(xs, int, N), N // 4)
        self.assertEqual(run(xs, (int, str), N), N // 2)
        self.assertEqual(run(xs, int | float, N), N // 2)
        self.assertEqual(run(xs, Plain, N), N // 4)
        self.assertEqual(run([1, 3], Odd, N), N // 2)
        with self.assertRaises(TypeError):
            run(xs, 5, N)


if __name__ == "__main__":
    unittest.main()
