"""What `del x[k]` and `x[k] = v` say of an object that refuses them."""

import types
import unittest


class Plain:
    pass


class Index:
    def __index__(self):
        return 0


def delete(x, k):
    del x[k]


def store(x, k):
    x[k] = None


def told(f, *args):
    try:
        f(*args)
    except TypeError as e:
        return str(e)
    return None


class RefusedItemDeletions(unittest.TestCase):
    def check(self, x, name, integers):
        other = f"'{name}' object does not support item deletion"
        place = f"'{name}' object {integers} support item deletion"
        for k in ("x", None, 1.5, (1,)):
            self.assertEqual(told(delete, x, k), other)
        for k in (0, 1, True, Index()):
            self.assertEqual(told(delete, x, k), place)
        for k in ("x", 0, Index()):
            self.assertEqual(
                told(store, x, k),
                f"'{name}' object does not support item assignment",
            )

    def test_types_with_sequence_slots(self):
        proxy = types.MappingProxyType({"x": 1, 1: 2})
        for x, name in (
            (proxy, "mappingproxy"),
            ((1, 2), "tuple"),
            ("ab", "str"),
            (b"ab", "bytes"),
            (frozenset([1]), "frozenset"),
            ({1}, "set"),
            (range(3), "range"),
            ({1: 2}.keys(), "dict_keys"),
            ({1: 2}.items(), "dict_items"),
            (Plain(), "Plain"),
        ):
            with self.subTest(name):
                self.check(x, name, "doesn't")

    def test_types_without(self):
        for x, name in (
            (3, "int"),
            (1.5, "float"),
            (None, "NoneType"),
            (object(), "object"),
            (len, "builtin_function_or_method"),
        ):
            with self.subTest(name):
                self.check(x, name, "does not")


if __name__ == "__main__":
    unittest.main()
