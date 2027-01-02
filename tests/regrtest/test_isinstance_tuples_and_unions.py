"""`isinstance(obj, (A, B))` and `isinstance(obj, A | B)` for an instance
of a Python class, in warm code: a miss, a hit at each position, and every
way a class can still answer otherwise (a `__class__` property, a
`__getattribute__`, a metaclass `__instancecheck__`, an ABC registration,
`os.PathLike`). And the unions themselves, built from plain classes: their
members, order, deduplication, equality and errors."""
import abc
import os
import types
import typing
import unittest

ROUNDS = 3000


class Plain:
    pass


class Other:
    pass


class Child(Plain):
    pass


class Slotted:
    __slots__ = ("a",)


def warm(check, *args):
    """`check`'s answers over a warm loop, which must all agree."""
    seen = {check(*args) for _ in range(ROUNDS)}
    assert len(seen) == 1, seen
    return seen.pop()


class TupleChecks(unittest.TestCase):
    def test_a_miss_on_builtin_classes(self):
        def check(o):
            return isinstance(o, (bytes, bytearray))
        for value in (Plain(), Slotted(), Child()):
            self.assertIs(warm(check, value), False)
        self.assertIs(warm(check, b"x"), True)
        self.assertIs(warm(check, bytearray(b"x")), True)

    def test_a_hit_at_each_position(self):
        def first(o):
            return isinstance(o, (Plain, Other, int))

        def last(o):
            return isinstance(o, (int, Other, Plain))
        for check in (first, last):
            self.assertIs(warm(check, Plain()), True)
            self.assertIs(warm(check, Child()), True)
            self.assertIs(warm(check, Other()), True)
            self.assertIs(warm(check, Slotted()), False)
            self.assertIs(warm(check, 3), True)
            self.assertIs(warm(check, "s"), False)

    def test_one_site_over_hits_and_misses(self):
        def check(o):
            return isinstance(o, (Other, str))
        values = [Plain(), Other(), "s", 3, Child(), Slotted(), None]
        want = [False, True, True, False, False, False, False]
        for _ in range(ROUNDS // 10):
            self.assertEqual([check(v) for v in values], want)

    def test_a_class_property_answers_a_miss(self):
        class Proxy:
            @property
            def __class__(self):
                return Other

        def check(o):
            return isinstance(o, (int, Other))
        self.assertIs(warm(check, Proxy()), True)
        self.assertIs(warm(check, Plain()), False)

    def test_a_class_property_that_changes_its_answer(self):
        class Turncoat:
            side = Plain

            @property
            def __class__(self):
                return self.side

        def check(o):
            return isinstance(o, (int, Other))
        o = Turncoat()
        self.assertIs(warm(check, o), False)
        Turncoat.side = Other
        self.assertIs(warm(check, o), True)

    def test_getattribute_answers_a_miss(self):
        class Liar:
            def __getattribute__(self, name):
                if name == "__class__":
                    return Other
                return object.__getattribute__(self, name)

        def check(o):
            return isinstance(o, (int, Other))
        self.assertIs(warm(check, Liar()), True)

    def test_a_class_read_that_raises(self):
        class Broken:
            @property
            def __class__(self):
                raise ValueError("no class")

        def check(o):
            return isinstance(o, (int, str))
        with self.assertRaises(ValueError):
            check(Broken())

    def test_metaclass_instancecheck_in_a_tuple(self):
        calls = []

        class Meta(type):
            def __instancecheck__(cls, obj):
                calls.append(obj)
                return getattr(obj, "ok", False)

        class Hooked(metaclass=Meta):
            pass

        def check(o):
            return isinstance(o, (int, Hooked))
        yes, no = Plain(), Plain()
        yes.ok = True
        self.assertIs(warm(check, yes), True)
        self.assertIs(warm(check, no), False)
        self.assertEqual(len(calls), 2 * ROUNDS)
        # (An exact instance is one before the hook is asked.)
        calls.clear()
        self.assertIs(check(Hooked()), True)
        self.assertEqual(calls, [])

    def test_abc_registration_in_a_tuple(self):
        class Shape(abc.ABC):
            pass

        class Late:
            pass

        def check(o):
            return isinstance(o, (int, Shape))
        o = Late()
        self.assertIs(warm(check, o), False)
        Shape.register(Late)
        self.assertIs(warm(check, o), True)

    def test_path_like_is_structural(self):
        class HasPath:
            def __fspath__(self):
                return "p"

        def check(o):
            return isinstance(o, (int, os.PathLike))
        self.assertIs(warm(check, HasPath()), True)
        self.assertIs(warm(check, Plain()), False)

    def test_nested_tuples_and_bad_entries(self):
        def nested(o):
            return isinstance(o, (int, (str, (Other, Plain))))
        self.assertIs(warm(nested, Plain()), True)
        self.assertIs(warm(nested, Slotted()), False)

        def bad(o):
            return isinstance(o, (int, 3))
        with self.assertRaises(TypeError):
            bad(Plain())
        # (A hit before the bad entry answers first.)
        self.assertIs(bad(3), True)

    def test_an_empty_tuple(self):
        def check(o):
            return isinstance(o, ())
        self.assertIs(warm(check, Plain()), False)


class UnionChecks(unittest.TestCase):
    def test_a_stored_union(self):
        both = int | Other

        def check(o):
            return isinstance(o, both)
        self.assertIs(warm(check, Plain()), False)
        self.assertIs(warm(check, Other()), True)
        self.assertIs(warm(check, 3), True)
        self.assertIs(warm(check, None), False)

    def test_a_union_written_in_the_call(self):
        def check(o):
            return isinstance(o, int | Plain | None)
        self.assertIs(warm(check, Plain()), True)
        self.assertIs(warm(check, Child()), True)
        self.assertIs(warm(check, Other()), False)
        self.assertIs(warm(check, None), True)
        self.assertIs(warm(check, 2.5), False)

    def test_a_class_property_under_a_union(self):
        class Proxy:
            @property
            def __class__(self):
                return Other
        both = int | Other

        def check(o):
            return isinstance(o, both)
        self.assertIs(warm(check, Proxy()), True)

    def test_an_abc_member(self):
        class Shape(abc.ABC):
            pass

        class Late:
            pass
        both = int | Shape

        def check(o):
            return isinstance(o, both)
        o = Late()
        self.assertIs(warm(check, o), False)
        Shape.register(Late)
        self.assertIs(warm(check, o), True)

    def test_issubclass_of_a_union(self):
        both = int | Plain
        self.assertTrue(issubclass(Child, both))
        self.assertTrue(issubclass(bool, both))
        self.assertFalse(issubclass(Other, both))


class UnionsOfPlainClasses(unittest.TestCase):
    def build(self, make):
        """`make()`'s union from a warm loop."""
        out = None
        for _ in range(ROUNDS):
            out = make()
        return out

    def test_members_in_order(self):
        self.assertEqual(self.build(lambda: int | str).__args__, (int, str))
        self.assertEqual(self.build(lambda: str | int).__args__, (str, int))
        self.assertEqual(
            self.build(lambda: int | str | Plain | None).__args__,
            (int, str, Plain, type(None)))
        self.assertEqual(self.build(lambda: None | int).__args__,
                         (type(None), int))

    def test_duplicates_collapse(self):
        self.assertIs(self.build(lambda: int | int), int)
        self.assertEqual(self.build(lambda: int | str | int).__args__,
                         (int, str))
        self.assertEqual(
            self.build(lambda: (int | str) | (str | float)).__args__,
            (int, str, float))
        self.assertEqual(self.build(lambda: int | None | None).__args__,
                         (int, type(None)))

    def test_each_union_is_its_own_object(self):
        a, b = int | str, int | str
        self.assertIsNot(a, b)
        self.assertEqual(a, b)
        self.assertEqual(a, str | int)
        self.assertEqual(hash(a), hash(str | int))
        self.assertNotEqual(a, int | float)

    def test_type_and_repr(self):
        u = self.build(lambda: int | None)
        self.assertIsInstance(u, types.UnionType)
        self.assertEqual(repr(u), "int | None")
        self.assertEqual(repr(self.build(lambda: Plain | int)),
                         "%s.Plain | int" % __name__)
        self.assertEqual(u.__parameters__, ())
        self.assertEqual(typing.get_args(u), (int, type(None)))
        self.assertIs(typing.get_origin(u), types.UnionType)

    def test_none_alone_is_no_union(self):
        with self.assertRaises(TypeError):
            None | None
        with self.assertRaises(TypeError):
            int | 3
        with self.assertRaises(TypeError):
            3 | int

    def test_a_metaclass_operator_comes_first(self):
        class Meta(type):
            def __or__(cls, other):
                return ("or", cls, other)

            def __ror__(cls, other):
                return ("ror", cls, other)

        class Hooked(metaclass=Meta):
            pass
        self.assertEqual(self.build(lambda: Hooked | int), ("or", Hooked, int))
        self.assertEqual(self.build(lambda: int | Hooked), ("ror", Hooked, int))
        self.assertEqual(self.build(lambda: Hooked | None),
                         ("or", Hooked, None))
        self.assertEqual(self.build(lambda: None | Hooked),
                         ("ror", Hooked, None))

    def test_a_union_with_other_members_keeps_them(self):
        T = typing.TypeVar("T")
        u = self.build(lambda: int | list[T])
        self.assertEqual(u.__args__, (int, list[T]))
        self.assertEqual(u.__parameters__, (T,))
        wide = self.build(lambda: u | str)
        self.assertEqual(wide.__args__, (int, list[T], str))
        self.assertEqual(wide.__parameters__, (T,))


if __name__ == "__main__":
    unittest.main()
