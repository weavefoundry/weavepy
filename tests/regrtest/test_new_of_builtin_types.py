"""``T.__new__(cls, ...)`` of the built-in types, called from Python code.

``super().__new__(cls, ...)`` and ``T.__new__(cls, ...)`` of subclasses with
and without ``__init__``, their keywords, and the calls they refuse.
"""

import unittest
from collections import OrderedDict

ROUNDS = 300


class Int(int):
    def __new__(cls, *args, **kwargs):
        return super().__new__(cls, *args, **kwargs)


class Float(float):
    def __new__(cls, *args, **kwargs):
        return super().__new__(cls, *args, **kwargs)


class Str(str):
    def __new__(cls, *args, **kwargs):
        return super().__new__(cls, *args, **kwargs)


class Bytes(bytes):
    def __new__(cls, *args, **kwargs):
        return super().__new__(cls, *args, **kwargs)


class Complex(complex):
    def __new__(cls, *args, **kwargs):
        return super().__new__(cls, *args, **kwargs)


class Tuple(tuple):
    def __new__(cls, *args):
        return tuple.__new__(cls, *args)


class Frozen(frozenset):
    def __new__(cls, *args):
        return frozenset.__new__(cls, *args)


class List(list):
    def __new__(cls, *args, **kwargs):
        made = super().__new__(cls, *args, **kwargs)
        made.extra = len(args)
        return made


class Dict(dict):
    def __new__(cls, *args, **kwargs):
        made = dict.__new__(cls, *args, **kwargs)
        made.extra = len(made)
        return made


class Set(set):
    def __new__(cls, *args):
        made = set.__new__(cls, *args)
        made.extra = len(made)
        return made


class Values(unittest.TestCase):
    def same(self, got, cls, base, want):
        self.assertIs(type(got), cls)
        self.assertEqual(base(got), want)
        self.assertEqual(got.__dict__ == {}, not hasattr(got, "extra"))

    def test_values(self):
        for _ in range(ROUNDS):
            self.same(Int(5), Int, int, 5)
            self.same(Int("12", 3), Int, int, 5)
            self.same(Int(b"7"), Int, int, 7)
            self.same(Int(2 ** 90), Int, int, 2 ** 90)
            self.same(Int(), Int, int, 0)
            self.same(Float(1.5), Float, float, 1.5)
            self.same(Float("2.5"), Float, float, 2.5)
            self.same(Float(3), Float, float, 3.0)
            self.same(Str("ab"), Str, str, "ab")
            self.same(Str(12), Str, str, "12")
            self.same(Str(), Str, str, "")
            self.same(Bytes(b"ab"), Bytes, bytes, b"ab")
            self.same(Bytes(3), Bytes, bytes, b"\0\0\0")
            self.same(Bytes([1, 2]), Bytes, bytes, b"\1\2")
            self.same(Complex(1, 2), Complex, complex, 1 + 2j)
            self.same(Tuple((1, 2)), Tuple, tuple, (1, 2))
            self.same(Tuple([1]), Tuple, tuple, (1,))
            self.same(Tuple("ab"), Tuple, tuple, ("a", "b"))
            self.same(Frozen([1, 1]), Frozen, frozenset, frozenset([1]))

    def test_keywords(self):
        for _ in range(ROUNDS):
            self.same(Str(b"ab", encoding="ascii"), Str, str, "ab")
            self.same(Str(b"\xff", "ascii", errors="replace"), Str, str,
                      "\ufffd")
            self.same(Str(object=3), Str, str, "3")
            self.same(Bytes("ab", encoding="utf-8"), Bytes, bytes, b"ab")
            self.same(Complex(real=1, imag=2), Complex, complex, 1 + 2j)
            self.same(Int("11", base=2), Int, int, 3)
            self.assertEqual(str.__new__(str, b"a", encoding="ascii"), "a")

    def test_containers_fill_in_init(self):
        for _ in range(ROUNDS):
            self.same(List([1, 2]), List, list, [1, 2])
            self.same(Dict({1: 2}, a=3), Dict, dict, {1: 2, "a": 3})
            self.same(Set([1, 2]), Set, set, {1, 2})
            self.assertEqual(Dict({1: 2}).extra, 0)
            self.assertEqual(Set([1, 2]).extra, 0)
            self.assertEqual(dict.__new__(dict, {1: 2}, a=3), {})
            self.assertEqual(list.__new__(list, [1, 2]), [])
            self.assertEqual(set.__new__(set, [1, 2]), set())
            self.assertEqual(bytearray.__new__(bytearray, 5), bytearray())
            self.assertIs(type(dict.__new__(OrderedDict)), OrderedDict)

    def test_a_subclass_s_value(self):
        # Another subclass's instance converts to the base's value.
        for _ in range(ROUNDS):
            self.same(Str(Str("x")), Str, str, "x")
            self.same(Int(Int(4)), Int, int, 4)
            self.same(Int(True), Int, int, 1)
            self.same(Tuple(Tuple((1,))), Tuple, tuple, (1,))

    def test_fresh_objects(self):
        for _ in range(ROUNDS):
            a, b = Tuple(()), Tuple(())
            self.assertIsNot(a, b)
            a.x = 1
            self.assertFalse(hasattr(b, "x"))


class Refusals(unittest.TestCase):
    def refused(self, error, text, call, *args, **kwargs):
        for _ in range(ROUNDS // 10):
            with self.assertRaises(error) as caught:
                call(*args, **kwargs)
            self.assertEqual(str(caught.exception), text)

    def test_first_argument(self):
        for t in (int, str, float, tuple, dict, list, set, frozenset, bytes,
                  object):
            n = t.__name__
            self.refused(TypeError, f"{n}.__new__(): not enough arguments",
                         t.__new__)
            self.refused(TypeError, f"{n}.__new__(X): X is not a type object "
                         "(int)", t.__new__, 5)

    def test_not_a_subtype(self):
        self.refused(TypeError, "str.__new__(int): int is not a subtype of "
                     "str", str.__new__, int)
        self.refused(TypeError, "dict.__new__(list): list is not a subtype "
                     "of dict", dict.__new__, list)
        self.refused(TypeError, "tuple.__new__(Str): Str is not a subtype "
                     "of tuple", tuple.__new__, Str, ())
        self.refused(TypeError, "int.__new__(bool) is not safe, use "
                     "bool.__new__()", int.__new__, bool, 1)

    def test_object(self):
        self.refused(TypeError, "object() takes no arguments",
                     object.__new__, object, 1)
        self.assertIs(type(object.__new__(object)), object)

    def test_values(self):
        self.refused(ValueError, "invalid literal for int() with base 10: "
                     "'x'", Int, "x")
        self.refused(ValueError, "could not convert string to float: 'x'",
                     Float, "x")
        self.refused(TypeError, "'int' object is not iterable", Tuple, 5)


class IterOfSubclasses(unittest.TestCase):
    """Generator expressions over ``self`` whose class has ``__iter__``."""

    def test_iter_in_arguments(self):
        class S(set):
            def __iter__(self):
                return iter(sorted(super().__iter__()))

            def key(self):
                return tuple(x for x in self)

        class D(dict):
            def __iter__(self):
                return iter(["k"])

            def key(self):
                return list(x for x in self)

        class L(list):
            def __iter__(self):
                yield from (1, 2)

            def key(self):
                return sum(x for x in self)

        for _ in range(ROUNDS):
            self.assertEqual(S([3, 1, 2]).key(), (1, 2, 3))
            self.assertEqual(D(a=1).key(), ["k"])
            self.assertEqual(L([5]).key(), 3)


if __name__ == "__main__":
    unittest.main()
