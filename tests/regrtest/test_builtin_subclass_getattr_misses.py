"""getattr(obj, name, default) and hasattr(obj, name) over instances of
built-in subclasses (named tuples, tuple, list, dict and str subclasses),
called from hot loops: misses answer the default, names the instance, the
class or the payload supply are found, and a class's __getattr__ hook still
runs for names nothing else supplies.
"""

import collections
import unittest

N = 300

NT = collections.namedtuple("NT", "a b c")


class TS(tuple):
    pass


class LS(list):
    pass


class DS(dict):
    pass


class SS(str):
    pass


class Hooked(list):
    def __getattr__(self, name):
        if name == "zz":
            return "hooked"
        raise AttributeError(name)


class Weird(str):
    def __hash__(self):
        return hash(str(self))

    def __eq__(self, other):
        return str(self) == other


def misses(obj, name):
    return [getattr(obj, name, None) for _ in range(N)]


def probes(obj, name):
    return [hasattr(obj, name) for _ in range(N)]


class BuiltinSubclassGetattrMisses(unittest.TestCase):
    def test_namedtuple(self):
        nt = NT(1, 2, 3)
        self.assertEqual(misses(nt, "zz"), [None] * N)
        self.assertEqual(probes(nt, "zz"), [False] * N)
        self.assertEqual(misses(nt, "b"), [2] * N)
        self.assertEqual(probes(nt, "c"), [True] * N)
        self.assertEqual(probes(nt, "count"), [True] * N)
        self.assertEqual(misses(nt, "count")[0](1), 1)
        self.assertEqual(probes(nt, "_asdict"), [True] * N)
        self.assertEqual(misses(nt, "_fields")[0], ("a", "b", "c"))
        self.assertEqual(misses(nt, "zz"), [None] * N)

    def test_tuple_subclass_instance_dict(self):
        ts = TS((1, 2))
        self.assertEqual(misses(ts, "zz"), [None] * N)
        ts.zz = 5
        self.assertEqual(misses(ts, "zz"), [5] * N)
        self.assertEqual(probes(ts, "zz"), [True] * N)
        del ts.zz
        self.assertEqual(misses(ts, "zz"), [None] * N)
        self.assertEqual(probes(ts, "zz"), [False] * N)

    def test_list_dict_str_subclasses(self):
        for obj in (LS([1]), DS(a=1), SS("x")):
            with self.subTest(type(obj).__name__):
                self.assertEqual(misses(obj, "zz"), [None] * N)
                self.assertEqual(probes(obj, "zz"), [False] * N)
                obj.zz = 7
                self.assertEqual(misses(obj, "zz"), [7] * N)
                self.assertEqual(probes(obj, "zz"), [True] * N)
                del obj.zz
                self.assertEqual(misses(obj, "zz"), [None] * N)

    def test_payload_methods(self):
        self.assertEqual(probes(LS(), "append"), [True] * N)
        self.assertEqual(probes(DS(), "keys"), [True] * N)
        self.assertEqual(probes(SS(""), "upper"), [True] * N)
        self.assertEqual(misses(SS("ab"), "upper")[0](), "AB")

    def test_class_attribute_added_later(self):
        class Late(tuple):
            pass

        obj = Late(())
        self.assertEqual(misses(obj, "zz"), [None] * N)
        Late.zz = "class"
        self.assertEqual(misses(obj, "zz"), ["class"] * N)
        del Late.zz
        self.assertEqual(misses(obj, "zz"), [None] * N)

    def test_hook_answers(self):
        h = Hooked()
        self.assertEqual(misses(h, "zz"), ["hooked"] * N)
        self.assertEqual(probes(h, "zz"), [True] * N)
        self.assertEqual(misses(h, "yy"), [None] * N)
        self.assertEqual(probes(h, "yy"), [False] * N)

    def test_exotic_instance_key(self):
        obj = LS()
        obj.__dict__[Weird("zz")] = 9
        self.assertEqual(misses(obj, "zz"), [9] * N)
        self.assertEqual(probes(obj, "zz"), [True] * N)

    def test_getattr_without_default_raises(self):
        nt = NT(1, 2, 3)
        for _ in range(N):
            with self.assertRaises(AttributeError) as cm:
                getattr(nt, "zz")
        self.assertEqual(cm.exception.name, "zz")
        self.assertIs(cm.exception.obj, nt)


if __name__ == "__main__":
    unittest.main()
