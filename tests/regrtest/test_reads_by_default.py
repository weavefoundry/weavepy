"""Attributes that a class gets from `object` and other built-in classes,
read as values, by way of the class, and through a `__getattribute__` that
passes the read on.  Each read is made often enough to be compiled."""

import collections
import io
import unittest

N = 600


def each(f, n=N):
    first = f()
    for _ in range(n):
        got = f()
        if got != first:
            raise AssertionError(f"{got!r} is not {first!r}")
    return first


class Plain:
    kind = "plain"

    def __init__(self):
        self.x = 1

    def m(self):
        return self.x

    @property
    def p(self):
        return self.x + 1

    @classmethod
    def c(cls):
        return cls

    @staticmethod
    def s():
        return "static"


class Passes(Plain):
    asked = 0

    def __getattribute__(self, name):
        if name != "asked":
            Passes.asked += 1
        return object.__getattribute__(self, name)


class Above(Plain):
    def __getattribute__(self, name):
        return super().__getattribute__(name)


class Items(list):
    pass


class Table(dict):
    def __getattr__(self, name):
        try:
            return self[name]
        except KeyError:
            raise AttributeError(name) from None


class Values(unittest.TestCase):
    def test_methods_of_many_kinds_at_one_line(self):
        def read(v):
            return v.__hash__

        values = [5, 1.5, "a", b"a", (1,), None, frozenset([1]), 10**30, True, len, each, range(3)]
        for v in values * 40:
            f = read(v)
            self.assertIs(f.__self__, v)
            self.assertEqual(f(), hash(v))
        for v in ([], {}, set(), bytearray()):
            self.assertIsNone(read(v))

    def test_methods_as_values(self):
        def read(v):
            return v.bit_length, v.__add__, v.__str__

        for v in [5, 255, 10**30, True] * 100:
            a, b, c = read(v)
            self.assertEqual((a(), b(1), c()), (v.bit_length(), v + 1, str(v)))

        def write(f):
            return f.write

        streams = [io.StringIO(), io.BytesIO()]
        for i in range(300):
            write(streams[0])("a")
            write(streams[1])(b"b")
        self.assertEqual(streams[0].getvalue(), "a" * 300)
        self.assertEqual(streams[1].getvalue(), b"b" * 300)

    def test_docstrings(self):
        def read(v):
            return v.__doc__

        def documented():
            "words"

        def bare():
            pass

        for v in [5, "a", [], {}, None] * 60:
            self.assertEqual(read(v), type(v).__doc__)
        for _ in range(N):
            self.assertEqual(read(documented), "words")
            self.assertIsNone(read(bare))
            self.assertEqual(read(5), int.__doc__)
        one, two = property(documented), property(doc="other words")
        for _ in range(N):
            self.assertEqual((read(one), read(two)), ("words", "other words"))
            self.assertIsNone(read(property(bare)))

    def test_a_function_with_a_method_of_its_own(self):
        def f():
            return 1

        def g():
            return 2

        def read(v):
            return v.__repr__

        for _ in range(N):
            self.assertIs(read(f).__self__, f)
        g.__repr__ = "mine"
        self.assertEqual(read(g), "mine")
        self.assertIs(read(f).__self__, f)


class EveryKind(unittest.TestCase):
    """Every special name of many kinds of value, read at one line that sees
    them all and at a line that has seen no other."""

    SOURCE = "def read(v):\n    try:\n        return v.%s\n    except AttributeError:\n        return 'missing'\n"

    def values(self):
        d = {"a": 1}
        got = [iter([1]), enumerate([1]), iter((1,)), iter({1}), iter(d), iter(d.values())]
        got += [iter(d.items()), reversed([1]), iter("a"), iter(b"a"), iter(range(2)), zip()]
        got += [map(int, []), filter(None, []), iter(int, 1), d.keys(), d.values(), d.items()]
        got += [1, 10**30, True, 1.5, 1j, "a", b"a", bytearray(b"a"), (1,), [1], {1}, frozenset(), d]
        got += [None, range(3), slice(1), memoryview(b"a"), int.__dict__, len, each, self.values]
        got += [property(each), property(doc="own"), staticmethod(each), classmethod(each)]
        got += [io.StringIO(), io.BytesIO(), int, Plain, Plain(), Items(), ValueError("a"), io]
        got += [(x for x in ()), each.__code__, Ellipsis, NotImplemented]
        return got

    def reader(self, name):
        scope = {}
        exec(self.SOURCE % name, scope)
        return scope["read"]

    def shown(self, x):
        if isinstance(x, (str, int, type(None))):
            return x
        return type(x), getattr(x, "__qualname__", None), getattr(x, "__name__", None)

    def test_one_line_for_all(self):
        values = self.values()
        names = sorted({n for v in values for n in dir(v) if n.startswith("__")})
        for name in names:
            want = [self.shown(self.reader(name)(v)) for v in values]
            read = self.reader(name)
            for _ in range(80):
                got = [read(v) for v in values]
            self.assertEqual([self.shown(x) for x in got], want, name)
            for v, x in zip(values, got):
                if type(x).__name__ in ("method", "method-wrapper", "builtin_function_or_method"):
                    if x is not len and name not in ("__init_subclass__", "__subclasshook__"):
                        owner = x.__self__
                        if owner is not None and name != "__new__":
                            self.assertTrue(owner is v or owner is type(v), name)


class Instances(unittest.TestCase):
    def test_default_methods(self):
        def read(v):
            return v.__str__, v.__repr__, v.__format__, v.__hash__, v.__sizeof__, v.__dir__

        a, b = Plain(), Plain()
        for v in [a, b] * 300:
            got = read(v)
            self.assertEqual([f.__self__ for f in got], [v] * 6)
            self.assertEqual(got[0](), got[1]())
        self.assertIn("Plain object", read(a)[0]())

        class Late(Plain):
            pass

        v = Late()
        self.assertIn("Late object", each(lambda: v.__str__()))
        read(v)
        Late.__str__ = lambda self: "late"
        self.assertEqual(each(lambda: read(v)[0]()), "late")
        del Late.__str__
        self.assertIn("Late object", each(lambda: read(v)[0]()))
        v.__str__ = "own"
        self.assertEqual(each(lambda: read(v)[0]), "own")

    def test_dictionaries_of_subclasses(self):
        def read(v):
            return v.__dict__

        made = [Items([1]), Table(a=1), ValueError("a"), Plain(), collections.Counter("a")]
        for i, v in enumerate(made):
            v.tag = i
        for _ in range(300):
            for i, v in enumerate(made):
                d = read(v)
                self.assertEqual(d["tag"], i)
                self.assertIs(d, read(v))
        read(made[0])["more"] = 2
        self.assertEqual(made[0].more, 2)
        self.assertEqual(made[1].a, 1)

        class Own(dict):
            def __init__(self):
                super().__init__()
                self.__dict__ = self

        own = Own()
        own.k = 5
        self.assertIs(each(lambda: read(own)), own)
        self.assertEqual(own["k"], 5)


class Methods(unittest.TestCase):
    def test_what_a_method_has_of_its_own(self):
        a, b = Plain(), Plain()
        one, same, other = a.m, a.m, b.m
        for _ in range(N):
            self.assertIs(one.__eq__(same), True)
            self.assertIs(one.__eq__(other), False)
            self.assertIs(one.__ne__(other), True)
            self.assertIs(one.__eq__(1), NotImplemented)
            self.assertEqual(one.__hash__(), hash(same))
            self.assertEqual(one.__repr__(), repr(one))
        kind = type(one)
        self.assertIs(kind.__eq__(one, same), True)
        self.assertIs(kind.__eq__(one, other), False)
        self.assertEqual(kind.__hash__(one), hash(one))
        self.assertIs(one.__getattribute__("__self__"), a)
        self.assertIs(one.__str__.__self__, one)
        with self.assertRaises(AttributeError):
            one.__setattr__("q", 1)
        self.assertFalse(hasattr(Plain.m, "q"))
        self.assertIs("a".upper.__eq__("a".upper), True)
        self.assertIs(len.__eq__(abs), False)
        self.assertEqual(one.__name__, "m")
        self.assertEqual(one.__doc__, None)


class PassedOn(unittest.TestCase):
    def check(self, v):
        self.assertEqual(each(lambda: v.x), 1)
        self.assertEqual(each(lambda: v.kind), "plain")
        self.assertEqual(each(lambda: v.m()), 1)
        self.assertEqual(each(lambda: v.p), 2)
        self.assertIs(each(lambda: v.c()), type(v))
        self.assertEqual(each(lambda: v.s()), "static")
        self.assertIs(each(lambda: v.__class__), type(v))
        self.assertEqual(each(lambda: v.__dict__), {"x": 1})
        m = v.m
        self.assertIs(m.__self__, v)
        self.assertIs(m.__func__, Plain.m)
        with self.assertRaisesRegex(AttributeError, "no attribute 'gone'"):
            v.gone
        for _ in range(N):
            self.assertFalse(hasattr(v, "gone"))

    def test_by_object(self):
        before = Passes.asked
        self.check(Passes())
        self.assertGreater(Passes.asked, before + 9 * N)

    def test_by_super(self):
        self.check(Above())

    def test_what_the_instance_shadows(self):
        def read(v, name):
            return object.__getattribute__(v, name)

        a, b = Plain(), Plain()
        b.kind, b.m, b.p2 = "own", "own m", 3
        for _ in range(N):
            self.assertEqual(read(a, "kind"), "plain")
            self.assertEqual(read(b, "kind"), "own")
            self.assertEqual(read(b, "m"), "own m")
            self.assertEqual(read(a, "m")(), 1)
            self.assertEqual(read(b, "p"), 2)
        Plain.kind = "changed"
        try:
            self.assertEqual(each(lambda: read(a, "kind")), "changed")
        finally:
            Plain.kind = "plain"
        items = Items([3, 1])
        items.tag = 1
        self.assertEqual(each(lambda: read(items, "tag")), 1)
        each(lambda: read(items, "sort"))
        read(items, "sort")()
        self.assertEqual(items, [1, 3])

    def test_errors_of_a_getter(self):
        class Fails(Passes):
            @property
            def p(self):
                raise KeyError("from the getter")

        v = Fails()
        for _ in range(N):
            with self.assertRaises(KeyError):
                v.p

    def test_a_class_of_its_own(self):
        class Says:
            @property
            def __class__(self):
                return int

        v = Says()
        self.assertIs(each(lambda: object.__getattribute__(v, "__class__")), int)


class Classes(unittest.TestCase):
    def test_reads(self):
        def read(t):
            return t.__doc__, t.__str__, t.__sizeof__, t.__hash__

        kinds = [int, str, list, OSError, collections.OrderedDict, Plain, type]
        first = [read(t) for t in kinds]
        for _ in range(200):
            for t, want in zip(kinds, first):
                got = read(t)
                self.assertEqual(got[0], want[0])
                for a, b in zip(got[1:], want[1:]):
                    self.assertIs(a, b)
        self.assertIs(first[5][1], object.__str__)
        self.assertIsNone(first[5][0])
        self.assertTrue(first[0][0].startswith("int("))
        self.assertIs(each(lambda: OSError.errno), vars(OSError)["errno"])
        self.assertIs(each(lambda: ValueError.args), vars(BaseException)["args"])

    def test_methods_of_type(self):
        class A:
            pass

        class B(A):
            pass

        for _ in range(N):
            self.assertEqual(B.mro(), [B, A, object])
            self.assertEqual(A.__subclasses__(), [B])
        self.assertEqual(type.mro(B), [B, A, object])
        b = B()
        self.assertTrue(each(lambda: type.__instancecheck__(A, b)))
        self.assertFalse(each(lambda: type.__instancecheck__(A, 1)))
        self.assertEqual(B.mro.__self__, B)
        with self.assertRaises(TypeError):
            type.mro()

        class HasMro:
            mro = "mine"

        self.assertEqual(each(lambda: HasMro.mro), "mine")

    def test_by_the_class(self):
        class Quiet(Plain):
            def __repr__(self):
                return "quiet"

        v = Quiet()
        self.assertEqual(each(lambda: object.__str__(v)), "quiet")
        self.assertIn("Quiet object", each(lambda: object.__repr__(v)))
        self.assertEqual(each(lambda: str.__repr__("a")), "'a'")
        self.assertEqual(each(lambda: int.__format__(5, "03")), "005")

    def test_a_metaclass_with_the_same_method(self):
        class Meta(type):
            def __repr__(cls):
                return "a class"

            def __len__(cls):
                return 3

        class Under(metaclass=Meta):
            pass

        self.assertIs(each(lambda: Under.__repr__), object.__repr__)
        self.assertEqual(each(lambda: Under.__len__()), 3)
        self.assertEqual(each(lambda: repr(Under)), "a class")
        self.assertIn("Under object", each(lambda: Under.__repr__(Under()).split(" at ")[0]))


if __name__ == "__main__":
    unittest.main()
