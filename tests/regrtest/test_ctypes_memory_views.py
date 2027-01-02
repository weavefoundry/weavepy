"""Views of what ctypes pointers point to, and arguments that a `from_param`
passes on as something else."""

import ctypes
import unittest
from ctypes import (
    POINTER, Structure, addressof, c_double, c_int, c_short, c_size_t,
    c_void_p, cast, memmove, py_object, pythonapi, sizeof,
)


class Pair(Structure):
    _fields_ = [("x", c_int), ("y", c_double)]


class Views(unittest.TestCase):
    def test_contents(self):
        shorts = (c_short * 10)(*range(10))
        found = cast(shorts, POINTER(c_short * 10)).contents
        with memoryview(found) as view:
            self.assertEqual(view.shape, (10,))
            self.assertEqual(view.format[-1], "h")
            self.assertEqual(view.itemsize, 2)
            self.assertFalse(view.readonly)
            self.assertEqual(bytes(view), bytes(shorts))
        self.assertEqual(bytes(found), bytes(shorts))
        view = memoryview(found).cast("B")
        view[0] = 7
        self.assertEqual(shorts[0], 7)
        shorts[1] = 9
        self.assertEqual(view[2], 9)

    def test_from_address(self):
        pair = Pair(1, 2.5)
        same = Pair.from_address(addressof(pair))
        view = memoryview(same)
        self.assertEqual((view.shape, view.nbytes), ((), sizeof(Pair)))
        self.assertEqual(bytes(same), bytes(pair))
        pair.x = 5
        self.assertEqual(bytes(view), bytes(pair))

    def test_a_struct_by_its_pointer(self):
        pairs = (Pair * 3)(Pair(1, 2), Pair(3, 4))
        third = cast(pairs, POINTER(Pair * 3)).contents
        self.assertEqual(memoryview(third).shape, (3,))
        self.assertEqual(bytes(third), bytes(pairs))


class Stands:
    def __init__(self, value):
        self._as_parameter_ = value


class Parameters(unittest.TestCase):
    def test_from_param(self):
        class Any(c_void_p):
            @classmethod
            def from_param(cls, value):
                return Stands(value)

        source = (c_int * 2)(3, 4)
        target = (c_int * 2)()
        copy = ctypes.CFUNCTYPE(c_void_p, Any, Any, c_size_t)(
            cast(memmove, c_void_p).value
        )
        copy(target, source, sizeof(source))
        self.assertEqual(list(target), [3, 4])
        copy(target, Stands(Stands(c_void_p(addressof(source) + 4))), 4)
        self.assertEqual(list(target), [4, 4])

    def test_without_types(self):
        f = pythonapi["PyLong_FromLong"]
        f.restype = py_object
        self.assertEqual(f(Stands(7)), 7)
        self.assertEqual(f(Stands(Stands(8))), 8)
        with self.assertRaises(ctypes.ArgumentError):
            f(object())


if __name__ == "__main__":
    unittest.main()
