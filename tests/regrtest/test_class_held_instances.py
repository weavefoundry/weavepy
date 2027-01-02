"""A class attribute holding an instance of another class (a registry's
`defaultdict`, a compiled pattern, an `object()` sentinel, a user
object), read off the class in a hot loop (`cls.handlers` in a class
method, `Reg.handlers` through a global). Each read gives what a fresh
lookup gives, before and after the value is replaced or removed, or its
class (or a base of it) gains or loses a `__get__`."""
import collections
import re
import unittest

ROUNDS = 3000


class Plain:
    pass


class Desc:
    def __get__(self, obj, owner=None):
        return ("got", owner.__name__)


def make():
    class Reg:
        handlers = collections.defaultdict(list)
        pattern = re.compile("a+")
        sentinel = object()
        thing = Plain()

        @classmethod
        def read(cls):
            return cls.handlers, cls.pattern, cls.sentinel, cls.thing

        @classmethod
        def one(cls):
            value = cls.thing
            return value
    return Reg


def warm(f):
    r = None
    for _ in range(ROUNDS):
        r = f()
    return r


class ClassHeldInstances(unittest.TestCase):
    def test_values_read_as_they_are(self):
        Reg = make()
        d = Reg.__dict__
        want = (d["handlers"], d["pattern"], d["sentinel"], d["thing"])
        got = warm(Reg.read)
        for a, b in zip(got, want):
            self.assertIs(a, b)

        def through_global():
            return Reg.handlers, Reg.thing
        h, t = warm(through_global)
        self.assertIs(h, d["handlers"])
        self.assertIs(t, d["thing"])

    def test_replaced_and_removed(self):
        Reg = make()
        warm(Reg.one)
        Reg.thing = new = Plain()
        self.assertIs(warm(Reg.one), new)
        del Reg.thing
        with self.assertRaises(AttributeError):
            warm(Reg.one)
        Reg.thing = 5
        self.assertEqual(warm(Reg.one), 5)

    def test_get_added_to_the_values_class(self):
        class Late:
            pass
        Reg = make()
        Reg.thing = Late()
        self.assertIsInstance(warm(Reg.one), Late)
        Late.__get__ = lambda self, obj, owner=None: "late"
        self.assertEqual(warm(Reg.one), "late")
        del Late.__get__
        self.assertIsInstance(warm(Reg.one), Late)

    def test_get_added_to_a_base_of_the_values_class(self):
        class Base:
            pass

        class Sub(Base):
            pass
        Reg = make()
        Reg.thing = Sub()
        self.assertIsInstance(warm(Reg.one), Sub)
        Base.__get__ = lambda self, obj, owner=None: "base"
        self.assertEqual(warm(Reg.one), "base")

    def test_a_descriptor_held_from_the_start(self):
        Reg = make()
        Reg.thing = Desc()
        self.assertEqual(warm(Reg.one), ("got", "Reg"))

    def test_the_value_dies_with_its_class(self):
        import gc
        import weakref
        Reg = make()
        warm(Reg.one)
        ref = weakref.ref(Reg.thing)
        Reg.thing = None
        gc.collect()
        self.assertIsNone(ref())
        self.assertIsNone(warm(Reg.one))


if __name__ == "__main__":
    unittest.main()
