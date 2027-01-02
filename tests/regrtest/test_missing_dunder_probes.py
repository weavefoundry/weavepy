"""getattr with a default, and hasattr, of dunders that an object lacks:
remembered by class, until the class or the object gets one."""

import unittest


class Plain:
    pass


class Slotted:
    __slots__ = ("a",)


class Hooked:
    def __getattr__(self, name):
        if name == "__probe__":
            return "hook"
        raise AttributeError(name)


class Reading:
    def __getattribute__(self, name):
        if name == "__probe__":
            return "read"
        return object.__getattribute__(self, name)


def probe(o):
    return getattr(o, "__probe__", None)


class Probes(unittest.TestCase):
    def test_nothing_there(self):
        for o in Plain(), Slotted(), Hooked, 5, "x", [], ValueError():
            for _ in range(50):
                self.assertIsNone(probe(o))
                self.assertFalse(hasattr(o, "__probe__"))

    def test_the_object_gets_one(self):
        o, other = Plain(), Plain()
        for _ in range(50):
            self.assertIsNone(probe(o))
        o.__probe__ = 1
        for _ in range(50):
            self.assertEqual(probe(o), 1)
            self.assertIsNone(probe(other))
        del o.__probe__
        self.assertIsNone(probe(o))
        o.__dict__["__probe__"] = 2
        self.assertEqual(probe(o), 2)
        o.__dict__ = {"__probe__": 3}
        self.assertEqual(probe(o), 3)

    def test_the_class_gets_one(self):
        class A:
            pass

        class B(A):
            pass

        o = B()
        for value in 1, 2:
            for _ in range(50):
                self.assertIsNone(probe(o))
            A.__probe__ = value
            for _ in range(50):
                self.assertEqual(probe(o), value)
                self.assertTrue(hasattr(o, "__probe__"))
            del A.__probe__
        B.__getattr__ = lambda self, name: name
        self.assertEqual(probe(o), "__probe__")
        del B.__getattr__
        self.assertIsNone(probe(o))
        B.__getattribute__ = lambda self, name: name * 2
        self.assertEqual(probe(o), "__probe__" * 2)
        del B.__getattribute__
        self.assertIsNone(probe(o))

    def test_another_class(self):
        class A:
            pass

        class B:
            __probe__ = "b"

        o = A()
        for _ in range(50):
            self.assertIsNone(probe(o))
        o.__class__ = B
        self.assertEqual(probe(o), "b")
        o.__class__ = A
        self.assertIsNone(probe(o))

    def test_other_bases(self):
        class X:
            pass

        class Y:
            __probe__ = "y"

        class A(X):
            pass

        o = A()
        for _ in range(50):
            self.assertIsNone(probe(o))
        A.__bases__ = (Y,)
        self.assertEqual(probe(o), "y")
        A.__bases__ = (X,)
        self.assertIsNone(probe(o))

    def test_hooks(self):
        for _ in range(50):
            self.assertEqual(probe(Hooked()), "hook")
            self.assertEqual(probe(Reading()), "read")
            self.assertIsNone(getattr(Hooked(), "__other__", None))
            self.assertIsNone(getattr(Reading(), "__other__", None))

    def test_dunders_with_a_part(self):
        o = Plain()
        for name in "__class__", "__dict__", "__doc__", "__module__", "__weakref__", "__init__", "__reduce_ex__":
            for _ in range(5):
                self.assertTrue(hasattr(o, name), name)
        for name in "__name__", "__qualname__", "__mro__", "__wrapped__", "__func__", "__isabstractmethod__":
            for _ in range(5):
                self.assertFalse(hasattr(o, name), name)
                self.assertIsNone(getattr(o, name, None), name)


if __name__ == "__main__":
    unittest.main()
