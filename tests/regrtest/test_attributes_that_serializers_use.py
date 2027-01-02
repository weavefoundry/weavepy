"""Reads of an instance's dictionary by name, and slots set through C.

A serializer written in C asks each object for its __dict__, and a validator
sets the slots of each object that it makes.
"""
import gc
import unittest
import weakref

try:
    import ctypes
    from ctypes import py_object
    api = ctypes.pythonapi
    set_attr = api.PyObject_GenericSetAttr
    set_attr.argtypes = [py_object] * 3
    set_attr.restype = ctypes.c_int
    read_attr = api.PyObject_GetAttr
    read_attr.argtypes = [py_object] * 2
    read_attr.restype = py_object
    has_attr = api.PyObject_HasAttr
    has_attr.argtypes = [py_object] * 2
    has_attr.restype = ctypes.c_int
except (ImportError, AttributeError):
    ctypes = None


class Plain:
    pass


class Slotted:
    __slots__ = ("a", "b")


class Both:
    __slots__ = ("__dict__", "a", "b")


class Lists(list):
    pass


class Hooked:
    def __getattr__(self, name):
        return "hook " + name


class Overridden:
    @property
    def __dict__(self):
        return {"made": "up"}


class Asked:
    def __getattribute__(self, name):
        if name == "__dict__":
            raise AttributeError(name)
        return object.__getattribute__(self, name)


def with_x(cls):
    one = cls()
    try:
        one.x = 1
    except AttributeError:
        pass
    return one


NAME = "__dict__"
EXPECTED = [
    (Plain, {"x": 1}),
    (Slotted, None),
    (Both, {"x": 1}),
    (Lists, {"x": 1}),
    (Hooked, {"x": 1}),
    (Overridden, {"made": "up"}),
    (Asked, None),
]


class Dictionaries(unittest.TestCase):
    def test_python_reads(self):
        for _ in range(60):
            for cls, expected in EXPECTED:
                one = with_x(cls)
                self.assertEqual(getattr(one, NAME, None), expected)
                self.assertEqual(hasattr(one, NAME), expected is not None)
        one = with_x(Plain)
        getattr(one, NAME)["y"] = 2
        self.assertEqual(one.y, 2)
        self.assertIs(getattr(one, NAME), one.__dict__)

    def test_a_class_that_changes(self):
        class Changing:
            pass

        one = with_x(Changing)
        for _ in range(60):
            self.assertEqual(getattr(one, NAME), {"x": 1})
        Changing.__getattribute__ = lambda self, name: name * 2
        self.assertEqual(getattr(one, NAME), NAME * 2)
        del Changing.__getattribute__
        self.assertEqual(getattr(one, NAME), {"x": 1})

    @unittest.skipIf(ctypes is None, "needs ctypes")
    def test_reads_by_c(self):
        for _ in range(60):
            for cls, expected in EXPECTED:
                one = with_x(cls)
                self.assertEqual(has_attr(one, NAME), expected is not None)
                if expected is None:
                    self.assertRaises(AttributeError, read_attr, one, NAME)
                else:
                    self.assertEqual(read_attr(one, NAME), expected)
        one = with_x(Plain)
        read_attr(one, NAME)["y"] = 2
        self.assertEqual(one.y, 2)
        self.assertIs(read_attr(one, NAME), one.__dict__)


class Noisy:
    def __init__(self, log):
        self.log = log

    def __del__(self):
        self.log.append("gone")


@unittest.skipIf(ctypes is None, "needs ctypes")
class SlotsSetByC(unittest.TestCase):
    def test_set_and_set_again(self):
        for cls in (Slotted, Both):
            for i in range(60):
                one = cls()
                self.assertEqual(set_attr(one, "a", i), 0)
                self.assertFalse(hasattr(one, "b"))
                self.assertEqual(set_attr(one, "b", [i]), 0)
                self.assertEqual((one.a, one.b), (i, [i]))
                self.assertEqual(set_attr(one, "a", "text"), 0)
                self.assertEqual(set_attr(one, "b", None), 0)
                self.assertEqual((one.a, one.b), ("text", None))

    def test_old_values_go(self):
        log = []
        for i in range(60):
            one = Slotted()
            set_attr(one, "a", Noisy(log))
            self.assertEqual(len(log), i)
            set_attr(one, "a", None)
            self.assertEqual(len(log), i + 1)

    def test_names_that_are_no_slots(self):
        class Child(Slotted):
            b = property(lambda self: "fixed")

        for _ in range(60):
            self.assertRaises(AttributeError, set_attr, Slotted(), "c", 1)
            self.assertRaises(AttributeError, set_attr, Child(), "b", 1)
            one = Child()
            set_attr(one, "a", 1)
            set_attr(one, "c", 2)
            self.assertEqual((one.a, one.b, one.c), (1, "fixed", 2))

    def test_a_slot_that_is_replaced(self):
        class Changing:
            __slots__ = ("a",)

        for _ in range(60):
            set_attr(Changing(), "a", 1)
        seen = []
        Changing.a = property(lambda self: 5, lambda self, v: seen.append(v))
        one = Changing()
        set_attr(one, "a", 7)
        self.assertEqual((one.a, seen), (5, [7]))

    def test_cycles_through_them(self):
        class Linked:
            __slots__ = ("a", "__weakref__")

        for _ in range(60):
            one = Linked()
            set_attr(one, "a", [one])
            ref = weakref.ref(one)
            del one
            gc.collect()
            self.assertIsNone(ref())

    def test_a_new_dictionary(self):
        for _ in range(60):
            one = Both()
            given = {"x": 3}
            set_attr(one, NAME, given)
            self.assertIs(one.__dict__, given)
            self.assertEqual(one.x, 3)
            set_attr(one, NAME, {"y": 4})
            self.assertEqual(one.y, 4)
            self.assertFalse(hasattr(one, "x"))
            self.assertRaises(TypeError, set_attr, one, NAME, 5)


@unittest.skipIf(ctypes is None, "needs ctypes")
class ObjectsInC(unittest.TestCase):
    def test_every_object_is_given_back(self):
        class Pair(ctypes.Structure):
            _fields_ = [("a", py_object), ("b", py_object)]

        values = [0, 1, -1, 2 ** 70, None, False, True, 0.0, "", (), [], {}]
        values += [{"a": 1}, {1: {}}, {1: {"a": 1}}]
        for v in values:
            self.assertIs(py_object(v).value, v)
            pair = Pair(v, None)
            self.assertIs(pair.a, v)
            self.assertIsNone(pair.b)
            pair.b = v
            self.assertIs(pair.b, v)
        row = (py_object * 2)()
        self.assertRaises(ValueError, row.__getitem__, 0)
        row[1] = 0
        self.assertEqual(row[1], 0)
        self.assertRaises(ValueError, getattr, py_object(), "value")


if __name__ == "__main__":
    unittest.main()
