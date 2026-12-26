"""Explicit dunder calls on builtin values, and their `__getitem__`.

`s.__hash__()`, `xs.__iter__()`, `(3).__str__()` and the like load the
kind's slot wrapper without building the miss's AttributeError, and a
compiled loop keeps the wrapper for the site; `s.__getitem__(i)` reads
the item without copying the sequence. Results, `NotImplemented`,
errors and the bound method's own attributes must match the ordinary
paths.
"""

import unittest

ROUNDS = 300


class SlotWrapperCalls(unittest.TestCase):

    def test_hash_and_repr(self):
        s, t, f = "hello", (1, 2), 2.5
        for _ in range(ROUNDS):
            self.assertEqual(s.__hash__(), hash(s))
            self.assertEqual(t.__hash__(), hash(t))
            self.assertEqual(f.__hash__(), hash(f))
            self.assertEqual((3).__str__(), "3")
            self.assertEqual(s.__repr__(), "'hello'")
            self.assertEqual((2.5).__repr__(), "2.5")

    def test_iter_and_sizeof(self):
        xs = [1, 2, 3]
        for _ in range(ROUNDS):
            it = xs.__iter__()
            self.assertEqual(list(it), [1, 2, 3])
            self.assertEqual(xs.__sizeof__(), xs.__sizeof__())
            self.assertIsInstance(xs.__sizeof__(), int)
            self.assertEqual(list({"a": 1}.__iter__()), ["a"])

    def test_comparisons_and_not_implemented(self):
        for _ in range(ROUNDS):
            self.assertIs((3).__lt__(4), True)
            self.assertIs((3).__lt__("x"), NotImplemented)
            self.assertIs("a".__lt__("b"), True)
            self.assertIs("a".__lt__(1), NotImplemented)
            self.assertIs((3).__eq__(3), True)
            self.assertIs((3).__eq__("3"), NotImplemented)
            self.assertIs((1.5).__ge__(1), True)

    def test_numbers(self):
        for _ in range(ROUNDS):
            self.assertEqual((3).__index__(), 3)
            self.assertEqual((7).__int__(), 7)
            self.assertEqual((2.5).__float__(), 2.5)
            self.assertEqual((3).__neg__(), -3)
            self.assertEqual((-2.5).__abs__(), 2.5)
            self.assertEqual((3).__format__("03d"), "003")
            self.assertEqual("ab".__format__(">4"), "  ab")
            self.assertEqual(True.__index__(), 1)
            self.assertEqual((10 ** 30).__index__(), 10 ** 30)

    def test_mixed_kinds_at_one_site(self):
        values = [3, "s", 2.5, (1,), [1], 10 ** 25, True, b"b", frozenset()]
        for _ in range(ROUNDS // 10):
            for v in values:
                self.assertEqual(v.__repr__(), repr(v))
                self.assertEqual(v.__str__(), str(v))

    def test_bound_method_attributes(self):
        s = "abc"
        m = s.__hash__
        self.assertIs(m.__self__, s)
        self.assertEqual(m.__name__, "__hash__")
        self.assertEqual(m(), hash(s))

    def test_missing_dunder(self):
        for _ in range(50):
            with self.assertRaises(AttributeError) as cm:
                (3).__nope__()
            self.assertIn("__nope__", str(cm.exception))
            with self.assertRaises(AttributeError):
                "s".__call__()

    def test_wrong_arguments(self):
        with self.assertRaises(TypeError):
            (3).__lt__()
        with self.assertRaises(TypeError):
            "s".__lt__()


class GetitemCalls(unittest.TestCase):

    def test_str_index(self):
        s = "h\u00e9llo"
        for _ in range(ROUNDS):
            self.assertEqual(s.__getitem__(0), "h")
            self.assertEqual(s.__getitem__(1), "\u00e9")
            self.assertEqual(s.__getitem__(-1), "o")
            self.assertEqual(str.__getitem__(s, -5), "h")
            self.assertEqual(s.__getitem__(True), "\u00e9")

    def test_str_slice(self):
        s = "h\u00e9llo"
        for _ in range(ROUNDS):
            self.assertEqual(s.__getitem__(slice(1, 4)), "\u00e9ll")
            self.assertEqual("abc".__getitem__(slice(None, None, -1)), "cba")
            self.assertEqual(s.__getitem__(slice(10, 20)), "")

    def test_str_errors(self):
        s = "h\u00e9llo"
        for bad in (5, -6, 10 ** 30):
            with self.assertRaises(IndexError):
                s.__getitem__(bad)
        with self.assertRaises(IndexError) as cm:
            s.__getitem__(9)
        self.assertEqual(str(cm.exception), "string index out of range")
        with self.assertRaises(TypeError) as cm:
            s.__getitem__("x")
        self.assertIn("string indices must be integers", str(cm.exception))

    def test_long_string_stays_cheap(self):
        s = "x" * 100000 + "y"
        for _ in range(2000):
            self.assertEqual(s.__getitem__(-1), "y")

    def test_bytes_tuple_list(self):
        for _ in range(ROUNDS):
            self.assertEqual(b"ab".__getitem__(1), 98)
            self.assertEqual(b"ab".__getitem__(-2), 97)
            self.assertEqual(bytearray(b"ab").__getitem__(-1), 98)
            self.assertEqual((1, 2).__getitem__(-2), 1)
            self.assertEqual([5, 6].__getitem__(1), 6)
            self.assertEqual(b"abc".__getitem__(slice(1, None)), b"bc")
        with self.assertRaises(IndexError) as cm:
            b"ab".__getitem__(5)
        self.assertEqual(str(cm.exception), "index out of range")
        with self.assertRaises(IndexError) as cm:
            bytearray(b"ab").__getitem__(5)
        self.assertEqual(str(cm.exception), "bytearray index out of range")
        with self.assertRaises(IndexError) as cm:
            (1,).__getitem__(3)
        self.assertEqual(str(cm.exception), "tuple index out of range")

    def test_index_through_dunder_index(self):
        class I:
            def __index__(self):
                return 1
        self.assertEqual("abc".__getitem__(I()), "b")
        self.assertEqual(b"abc".__getitem__(I()), 98)
        self.assertEqual((7, 8).__getitem__(I()), 8)


if __name__ == "__main__":
    unittest.main()
