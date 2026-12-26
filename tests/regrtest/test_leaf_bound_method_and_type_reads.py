"""Small helper methods that hand back a bound method or ask `type(x)`.

A method whose body only reads attributes and calls `type` and other
pure builtins (a test case's choice of an equality function, a
dispatcher's `return self._handlers.get(type(x)) or self._default`) is
evaluated without a frame once it is warm. Each case runs hot and must
agree with CPython: the method it returns bound to the right instance,
an instance or class change seen at the next call, and `type(x)` of every
kind of value.
"""

import unittest

N = 400


class Picker:
    def __init__(self):
        self.table = {int: self.for_int, str: "by_name"}

    def pick(self, a, b):
        if type(a) == type(b):
            f = self.table.get(type(a))
            if f is not None:
                if isinstance(f, str):
                    f = getattr(self, f)
                return f
        return self.default

    def default(self, a, b):
        return ("default", a == b)

    def for_int(self, a, b):
        return ("int", a - b)

    def by_name(self, a, b):
        return ("str", a + b)

    def bound(self):
        return self.default

    def kind(self, x):
        return type(x)

    def same_kind(self, x, y):
        return type(x) is type(y)

    def kind_name(self, x):
        return type(x).__name__


class Sub(Picker):
    def default(self, a, b):
        return ("sub", a, b)


class LeafBoundMethodTests(unittest.TestCase):
    def test_pick_and_call(self):
        def run():
            p = Picker()
            out = set()
            for i in range(N):
                out.add(p.pick(i, 1)(3, 1))
                out.add(p.pick("a", "b")("x", "y"))
                out.add(p.pick(1.5, 2.5)(1.5, 1.5))
                out.add(p.pick(i, "s")(0, 1))
            return sorted(out)

        self.assertEqual(
            run(), [("default", False), ("default", True), ("int", 2), ("str", "xy")]
        )

    def test_bound_to_each_instance(self):
        def run():
            a, b, s = Picker(), Picker(), Sub()
            out = set()
            for i in range(N):
                for o in (a, b, s):
                    m = o.bound()
                    out.add((m.__self__ is o, m.__func__ is type(o).default, m(1, 1)))
            return sorted(out, key=str)

        self.assertEqual(
            run(), [(True, True, ("default", True)), (True, True, ("sub", 1, 1))]
        )

    def test_instance_takes_the_name(self):
        def run():
            p = Picker()
            q = Picker()
            out = []
            for i in range(N):
                if i == N // 2:
                    p.default = lambda a, b: "own"
                if i == N - 20:
                    del p.default
                out.append((p.bound()(1, 2), q.bound()(1, 2)))
            return out[0], out[N // 2], out[-1], len(set(out))

        self.assertEqual(
            run(),
            (
                (("default", False), ("default", False)),
                ("own", ("default", False)),
                (("default", False), ("default", False)),
                2,
            ),
        )

    def test_class_replaces_the_method(self):
        class Local(Picker):
            pass

        def run():
            p = Local()
            out = []
            for i in range(N):
                if i == N // 2:
                    Local.default = lambda self, a, b: "class"
                if i == N - 20:
                    Picker.extra = 1
                    del Picker.extra
                out.append(p.bound()(1, 2))
            return out[0], out[N // 2], out[-1], len(set(out))

        self.assertEqual(run(), (("default", False), "class", "class", 2))

    def test_attributes_before_and_after(self):
        def run():
            out = set()
            for i in range(N):
                p = Picker()
                if i % 3 == 0:
                    p.extra = i
                if i % 5 == 0:
                    p.default = lambda a, b: "own"
                if i % 7 == 0:
                    p.more = 1
                out.add(p.bound()(2, 2))
            return sorted(out, key=str)

        self.assertEqual(run(), [("default", True), "own"])


class LeafTypeTests(unittest.TestCase):
    def test_every_kind_of_value(self):
        class K:
            pass

        def run():
            p = Picker()
            values = [1, 2**70, 1.5, True, None, "s", b"b", (1,), [1], {1: 2}, {1}, K(), K, len, 3j]
            out = set()
            for i in range(N):
                for v in values:
                    out.add(p.kind(v))
            return out

        want = {int, float, bool, type(None), str, bytes, tuple, list, dict, set, type, complex, type(len)}
        got = run()
        self.assertEqual({t for t in got if t.__name__ != "K"}, want)
        self.assertEqual(len(got), len(want) + 1)

    def test_same_kind_and_name(self):
        def run():
            p = Picker()
            out = set()
            for i in range(N):
                out.add((p.same_kind(i, 2), p.same_kind(i, 2.0), p.same_kind(True, 1)))
                out.add(p.kind_name(i % 2 == 0))
                out.add(p.kind_name(float(i)))
            return sorted(out, key=str)

        self.assertEqual(run(), [(True, False, False), "bool", "float"])

    def test_subclasses_and_metaclasses(self):
        class Meta(type):
            pass

        class WithMeta(metaclass=Meta):
            pass

        class MyInt(int):
            pass

        class Lying:
            @property
            def __class__(self):
                return int

        def run():
            p = Picker()
            out = set()
            for i in range(N):
                out.add(p.kind(MyInt(i)) is MyInt)
                out.add(p.kind(WithMeta) is Meta)
                out.add(p.kind(WithMeta()) is WithMeta)
                out.add(p.kind(Lying()) is Lying)
                out.add(p.same_kind(MyInt(1), 1))
            return out

        self.assertEqual(run(), {True, False})

    def test_type_rebound(self):
        import builtins

        def run():
            p = Picker()
            out = []
            for i in range(N):
                if i == N // 2:
                    builtins.type = lambda x: "fake"
                out.append(p.kind(i))
            return out[0], out[-1], len(set(out))

        real = builtins.type
        try:
            got = run()
        finally:
            builtins.type = real
        self.assertEqual(got, (int, "fake", 2))


if __name__ == "__main__":
    unittest.main()
