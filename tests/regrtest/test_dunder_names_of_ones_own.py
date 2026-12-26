"""Attributes whose names look like Python's own but aren't.

A name with two underscores on either side is any other name to an attribute
read, unless ``type`` or ``object`` defines it.  These read such names in
loops, through instances, classes, bases, and metaclasses.
"""
import abc
import functools
import types
import unittest

N = 300


class Base:
    __value__ = 5
    __made__ = [1]
    __html_escape__ = "text"

    def __init__(self):
        self.__own__ = 3

    def __twice__(self, x=1):
        return x * 2

    @property
    def __size_of__(self):
        return self.__own__ + 1

    @staticmethod
    def __still__(x):
        return x + 1

    @classmethod
    def __klass__(cls):
        return cls.__name__


class Derived(Base):
    pass


class Slotted:
    __slots__ = ("__inner__",)

    def __init__(self, v):
        self.__inner__ = v


def raised(f, *args):
    try:
        return f(*args)
    except AttributeError as e:
        return str(e)


class ReadTest(unittest.TestCase):
    def test_instance(self):
        o = Derived()
        for i in range(N):
            self.assertEqual(o.__value__, 5)
            self.assertEqual(o.__own__, 3)
            self.assertEqual(o.__size_of__, 4)
            self.assertEqual(o.__twice__(i), 2 * i)
            bound = o.__twice__
            self.assertIs(bound.__self__, o)
            self.assertIs(bound.__func__, Base.__twice__)
            self.assertEqual(o.__still__(i), i + 1)
            self.assertEqual(o.__klass__(), "Derived")
            self.assertIs(o.__made__, Base.__made__)

    def test_class(self):
        for i in range(N):
            self.assertEqual(Derived.__value__, 5)
            self.assertIs(Derived.__made__, Base.__made__)
            self.assertEqual(Derived.__twice__(None, i), 2 * i)
            self.assertIs(Derived.__twice__, Base.__twice__)
            self.assertEqual(Derived.__still__(i), i + 1)
            self.assertEqual(Derived.__klass__(), "Derived")
            self.assertIsInstance(Derived.__size_of__, property)

    def test_by_name(self):
        o = Derived()
        for i in range(N):
            self.assertEqual(getattr(o, "__value__"), 5)
            self.assertEqual(getattr(o, "__size_of__", None), 4)
            self.assertEqual(getattr(o, "__twice__", None)(i), 2 * i)
            self.assertEqual(getattr(o, "__nothing__", i), i)
            self.assertTrue(hasattr(o, "__own__"))
            self.assertTrue(hasattr(o, "__twice__"))
            self.assertFalse(hasattr(o, "__nothing__"))
            self.assertEqual(getattr(Derived, "__value__", None), 5)
            self.assertFalse(hasattr(Derived, "__own__"))

    def test_changes(self):
        class C:
            __cv__ = 0
        o = C()
        seen = []
        for i in range(N):
            if i == 100:
                C.__cv__ = 1
            elif i == 200:
                o.__cv__ = 2
            elif i == 250:
                del o.__cv__
            seen.append((o.__cv__, C.__cv__, getattr(o, "__cv__")))
        self.assertEqual(seen, [(0, 0, 0)] * 100 + [(1, 1, 1)] * 100
                         + [(2, 1, 2)] * 50 + [(1, 1, 1)] * 50)

    def test_property_later(self):
        class C:
            def __thing__(self):
                return 1
        o = C()
        o.__dict__["__thing__"] = lambda: 2
        got = []
        for i in range(N):
            if i == 150:
                C.__thing__ = property(lambda self: lambda: 3)
            got.append(o.__thing__())
        self.assertEqual(got, [2] * 150 + [3] * 150)

    def test_slots(self):
        s, empty = Slotted(4), Slotted(1)
        del empty.__inner__
        for i in range(N):
            self.assertEqual(s.__inner__, 4)
            s.__inner__ = 4
            self.assertFalse(hasattr(empty, "__inner__"))
            self.assertTrue(hasattr(s, "__inner__"))

    def test_missing(self):
        o = Derived()
        for i in range(N):
            self.assertEqual(raised(lambda: o.__nothing__),
                             "'Derived' object has no attribute '__nothing__'")
            self.assertEqual(raised(lambda: Derived.__nothing__),
                             "type object 'Derived' has no attribute "
                             "'__nothing__'")


class HookTest(unittest.TestCase):
    def test_metaclass(self):
        class Meta(type):
            __value__ = property(lambda cls: "meta")
            __plain__ = 9

            def __asked__(cls):
                return cls.__name__

        class C(metaclass=Meta):
            __value__ = 1
            __plain__ = 2
        o = C()
        for i in range(N):
            self.assertEqual(C.__value__, "meta")
            self.assertEqual(o.__value__, 1)
            self.assertEqual(C.__plain__, 2)
            self.assertEqual(C.__asked__(), "C")
            self.assertFalse(hasattr(o, "__asked__"))

    def test_getattr(self):
        class C:
            __known__ = 1

            def __getattr__(self, name):
                return name
        o = C()
        for i in range(N):
            self.assertEqual(o.__known__, 1)
            self.assertEqual(o.__unknown__, "__unknown__")
            self.assertEqual(getattr(o, "__other__", None), "__other__")

    def test_getattribute(self):
        class C:
            __known__ = 1

            def __getattribute__(self, name):
                return name
        o = C()
        for i in range(N):
            self.assertEqual(o.__known__, "__known__")
            self.assertEqual(getattr(o, "__known__"), "__known__")

    def test_descriptor(self):
        class D:
            def __get__(self, obj, cls):
                return obj is None, cls.__name__

        class C:
            __d__ = D()
        o = C()
        for i in range(N):
            self.assertEqual(o.__d__, (False, "C"))
            self.assertEqual(C.__d__, (True, "C"))
            self.assertEqual(getattr(o, "__d__", None), (False, "C"))

    def test_abc(self):
        class A(abc.ABC):
            __kind__ = "a"

            @abc.abstractmethod
            def __do__(self): ...

        class B(A):
            def __do__(self):
                return "did"
        b = B()
        for i in range(N):
            self.assertEqual((b.__kind__, B.__kind__, b.__do__()),
                             ("a", "a", "did"))


class PythonsOwnTest(unittest.TestCase):
    """Names that ``type`` or ``object`` has a part in stay as they were."""

    def test_names(self):
        class C:
            """Doc."""
            __slots__ = ("a", "__weakref__", "__dict__")
            __match_args__ = ("a",)
        o = C()
        for i in range(N):
            self.assertEqual(o.__doc__, "Doc.")
            self.assertEqual(o.__module__, __name__)
            self.assertIs(o.__class__, C)
            self.assertIsNone(o.__weakref__)
            self.assertEqual(o.__dict__, {})
            self.assertFalse(hasattr(o, "__name__"))
            self.assertFalse(hasattr(o, "__qualname__"))
            self.assertFalse(hasattr(o, "__mro__"))
            self.assertFalse(hasattr(o, "__bases__"))
            self.assertEqual(o.__match_args__, ("a",))
            self.assertEqual(C.__match_args__, ("a",))
            self.assertEqual(o.__slots__, C.__slots__)

    def test_builtin_bases(self):
        class S(str):
            __mark__ = 1

        class E(ValueError):
            __mark__ = 2

        class L(list):
            def __mark__(self):
                return len(self)
        s, e, xs = S("x"), E("y"), L([1, 2])
        for i in range(N):
            self.assertEqual((s.__mark__, e.__mark__, xs.__mark__()),
                             (1, 2, 2))
            self.assertEqual(getattr(s, "__mark__", None), 1)
            self.assertIsNone(e.__cause__)
            self.assertFalse(hasattr(e, "__nope__"))
            self.assertFalse(hasattr(s, "__nope__"))

    def test_wrapped(self):
        def f():
            """F."""

        @functools.wraps(f)
        def g():
            pass

        class C:
            method = g
        for i in range(N):
            self.assertIs(g.__wrapped__, f)
            self.assertIs(C().method.__wrapped__, f)
            self.assertFalse(hasattr(f, "__wrapped__"))

    def test_module(self):
        m = types.ModuleType("m")
        m.__version__ = "1"
        for i in range(N):
            self.assertEqual(m.__version__, "1")
            self.assertEqual(getattr(m, "__version__", None), "1")
            self.assertIsNone(getattr(m, "__author__", None))

    def test_super(self):
        class C(Derived):
            def __twice__(self, x=1):
                return super().__twice__(x) + 1

            @property
            def __size_of__(self):
                return super().__size_of__ * 2
        o = C()
        for i in range(N):
            self.assertEqual(o.__twice__(i), 2 * i + 1)
            self.assertEqual(o.__size_of__, 8)


if __name__ == "__main__":
    unittest.main()
