"""Methods of a `mappingproxy` over objects other than a plain dict, called
in loops: an `OrderedDict` (as `inspect.Signature.parameters` is), a dict
subclass with Python methods, one whose instance shadows a method, a
class with its own `__getattribute__`, and `inspect.Signature.bind`."""

import collections
import inspect
import types
import unittest

N = 300


class PyValues(dict):
    def values(self):
        return ["py"]

    def get(self, k, d=None):
        return ("got", k)


class Shadow(dict):
    pass


class Hooked(collections.OrderedDict):
    def __getattribute__(self, name):
        if name == "keys":
            return lambda: ["hooked"]
        return super().__getattribute__(name)


class WrappedMethodTest(unittest.TestCase):
    def test_ordered_dict(self):
        od = collections.OrderedDict(a=1, b=2)
        mp = types.MappingProxyType(od)
        for _ in range(N):
            self.assertEqual(list(mp.values()), [1, 2])
            self.assertEqual(list(mp.keys()), ["a", "b"])
            self.assertEqual(list(mp.items()), [("a", 1), ("b", 2)])
            self.assertEqual(mp.get("a"), 1)
            self.assertEqual(mp.get("z", 9), 9)
            self.assertEqual(mp.copy(), od)
            self.assertIsInstance(mp.copy(), collections.OrderedDict)
            self.assertEqual(len(mp), 2)
            self.assertIn("a", mp)
        od["c"] = 3
        self.assertEqual(list(mp.values()), [1, 2, 3])

    def test_python_methods_and_shadowing(self):
        mp = types.MappingProxyType(PyValues(a=1))
        s = Shadow(a=1)
        s.values = lambda: ["shadow"]
        ms = types.MappingProxyType(s)
        mh = types.MappingProxyType(Hooked(a=1))
        for _ in range(N):
            self.assertEqual(mp.values(), ["py"])
            self.assertEqual(mp.get("a"), ("got", "a"))
            self.assertEqual(ms.values(), ["shadow"])
            self.assertEqual(list(ms.keys()), ["a"])
            self.assertEqual(mh.keys(), ["hooked"])
            self.assertEqual(list(mh.values()), [1])

    def test_errors(self):
        mp = types.MappingProxyType(collections.OrderedDict(a=1))
        for _ in range(N // 3):
            with self.assertRaises(TypeError):
                mp.values(1)
            with self.assertRaises(TypeError):
                mp.get()

    def test_signature_bind(self):
        def f(a, b=1, *c, d=2, **e):
            pass

        sig = inspect.signature(f)
        for i in range(N):
            ba = sig.bind(i, 2, 3, d=4, z=5)
            self.assertEqual(ba.arguments, {"a": i, "b": 2, "c": (3,), "d": 4, "e": {"z": 5}})
            with self.assertRaises(TypeError):
                sig.bind()


if __name__ == "__main__":
    unittest.main()
