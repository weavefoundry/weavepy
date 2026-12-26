"""What a class says of the size and the shape of its instances, the errors of
`type`'s own constructor, and which class's `__init__` a class statement runs."""

import abc
import enum
import struct
import sys
import unittest

WORD = struct.calcsize("P")


class Sizes(unittest.TestCase):
    def shape(self, cls):
        return (cls.__basicsize__ // WORD, cls.__itemsize__,
                cls.__dictoffset__ != 0, cls.__weakrefoffset__ != 0)

    def test_built_in_classes(self):
        self.assertEqual(self.shape(object), (2, 0, False, False))
        self.assertEqual(self.shape(float), (3, 0, False, False))
        self.assertEqual(self.shape(list), (5, 0, False, False))
        self.assertEqual(tuple.__itemsize__, WORD)
        self.assertEqual((int.__basicsize__, int.__itemsize__), (3 * WORD, 4))
        self.assertEqual(bytes.__itemsize__, 1)
        self.assertGreater(type.__basicsize__, 50 * WORD)
        self.assertGreater(type.__itemsize__, 0)
        self.assertNotEqual(type.__dictoffset__, 0)

    def test_classes_made_in_python(self):
        class Plain:
            pass

        class Slotted:
            __slots__ = ("a", "b")

        class More(Slotted):
            __slots__ = ("c",)

        class Meta(type):
            pass

        self.assertEqual(self.shape(Slotted), (4, 0, False, False))
        self.assertEqual(self.shape(More), (5, 0, False, False))
        self.assertEqual(self.shape(Plain)[2:], (True, True))
        self.assertGreaterEqual(Meta.__basicsize__, type.__basicsize__)

    def test_size_of_an_int(self):
        for n, digits in ((0, 1), (1, 1), (2 ** 30 - 1, 1), (2 ** 30, 2), (-2 ** 60, 3), (2 ** 300, 11)):
            self.assertEqual(n.__sizeof__(), int.__basicsize__ + 4 * digits, n)


class Constructor(unittest.TestCase):
    def error(self, *args):
        with self.assertRaises(TypeError) as caught:
            type(*args)
        return str(caught.exception)

    def test_arguments_of_type(self):
        self.assertEqual(self.error(5, (), {}), "type.__new__() argument 1 must be str, not int")
        self.assertEqual(self.error("A", [], {}), "type.__new__() argument 2 must be tuple, not list")
        self.assertEqual(self.error("A", (), None), "type.__new__() argument 3 must be dict, not None")
        self.assertTrue(self.error("A", (1,), {}).startswith("metaclass conflict"))
        self.assertEqual(self.error("A", (object(),), {}), "bases must be types")

    def test_whose_init_runs(self):
        ran = []

        class Meta(type):
            def __init__(cls, name, bases, ns, **kwargs):
                ran.append((name, kwargs))

        class Other(type):
            def __new__(mcls, name, bases, ns, **kwargs):
                if "other" in kwargs:
                    # An instance of another metaclass.
                    return type(name, bases, ns)
                return super().__new__(mcls, name, bases, ns)

            def __init__(cls, name, bases, ns, **kwargs):
                ran.append((name, kwargs))

        class A(metaclass=Meta):
            pass

        class B(metaclass=Other):
            pass

        class C(metaclass=Other, other=1):
            pass

        def function(name, bases, ns):
            return name

        class D(metaclass=function):
            pass

        self.assertEqual(ran, [("A", {}), ("B", {})])
        self.assertIs(type(C), type)
        self.assertEqual(D, "D")

    def test_well_known_metaclasses(self):
        class Shape(abc.ABC):
            @abc.abstractmethod
            def area(self): ...

        class Color(enum.Enum):
            RED = 1

        self.assertRaises(TypeError, Shape)
        self.assertIs(type(Color), enum.EnumType)
        self.assertEqual(Color(1).name, "RED")


if __name__ == "__main__":
    unittest.main()
