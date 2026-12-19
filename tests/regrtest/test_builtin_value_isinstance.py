"""isinstance() of builtin values (str, int, bool, None, float, bytes,
tuple, list, dict) against plain classes, tuples of them, ABCs and
classes with __instancecheck__, in loops long enough for every tier."""

import collections.abc
import numbers
import unittest

N = 3000


class Meta(type):
    def __instancecheck__(cls, obj):
        return obj == "magic"


class Magic(metaclass=Meta):
    pass


class Plain:
    pass


VALUES = ["s", 3, True, None, 2.5, b"b", (1,), [1], {"k": 1}]


class BuiltinValueIsinstance(unittest.TestCase):
    def run_all(self, spec):
        out = None
        for _ in range(N // 10):
            out = [isinstance(v, spec) for v in VALUES]
        return out

    def test_single_classes(self):
        self.assertEqual(self.run_all(str), [True] + [False] * 8)
        self.assertEqual(
            self.run_all(int), [False, True, True, False, False, False, False, False, False]
        )
        self.assertEqual(self.run_all(bool), [False, False, True] + [False] * 6)
        self.assertEqual(self.run_all(object), [True] * 9)
        self.assertEqual(self.run_all(type(None)), [False] * 3 + [True] + [False] * 5)
        self.assertEqual(self.run_all(Plain), [False] * 9)

    def test_tuples_in_order(self):
        self.assertEqual(
            self.run_all((bytes, bytearray)), [False] * 5 + [True] + [False] * 3
        )
        self.assertEqual(
            self.run_all((list, tuple, dict)), [False] * 6 + [True] * 3
        )
        # The first match answers before a later entry that isn't a class.
        for _ in range(N):
            self.assertTrue(isinstance("s", (str, 5)))
        with self.assertRaises(TypeError):
            isinstance("s", (bytes, 5))
        with self.assertRaises(TypeError):
            isinstance("s", 5)

    def test_abcs_and_hooks(self):
        self.assertEqual(
            self.run_all(numbers.Number), [False, True, True, False, True] + [False] * 4
        )
        self.assertEqual(
            self.run_all(collections.abc.Sequence),
            [True, False, False, False, False, True, True, True, False],
        )
        self.assertEqual(self.run_all((bytes, collections.abc.Mapping))[8], True)
        for _ in range(N):
            self.assertTrue(isinstance("magic", Magic))
            self.assertFalse(isinstance("other", Magic))
            self.assertTrue(isinstance("magic", (int, Magic)))

    def test_nested_tuples_and_unions(self):
        for _ in range(N):
            self.assertTrue(isinstance(3, (str, (bytes, int))))
            self.assertTrue(isinstance(3, str | int))
            self.assertFalse(isinstance(3, str | bytes))

    def test_subclass_values(self):
        class S(str):
            pass

        class I(int):
            pass

        for _ in range(N):
            self.assertTrue(isinstance(S("x"), str))
            self.assertFalse(isinstance("x", S))
            self.assertTrue(isinstance(I(1), (bytes, int)))
            self.assertFalse(isinstance(1, I))


if __name__ == "__main__":
    unittest.main()
