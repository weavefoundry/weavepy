"""Generic aliases, unions and namespaces compared, hashed, and looked up:
what each equals, in loops long enough for compiled code."""

import collections
import itertools
import types
import typing
import unittest
from typing import Annotated, Any, Dict, List, Literal, Optional

N = 400


class Plain:
    pass


class Always:
    def __eq__(self, other):
        return True

    __hash__ = None


class Declines:
    def __init__(self, v):
        self.v = v

    def __eq__(self, other):
        if not isinstance(other, Declines):
            return NotImplemented
        return self.v == other.v

    def __hash__(self):
        return hash(self.v)


class Sub(Declines):
    pass


class MetaEq(type):
    def __eq__(cls, other):
        return other == 5 or cls is other

    def __hash__(cls):
        return 7


class OddClass(metaclass=MetaEq):
    pass


T = typing.TypeVar("T")
PLAIN = Plain()


def objects():
    return [
        dict[str, int], dict[str, int], dict[str, str], list[int], list[int],
        tuple[int, ...], tuple[()], list[list[int]], list[list[int]],
        list[T], list[Plain], next(iter(tuple[int])), tuple[int],
        type[int], collections.abc.Callable[[int], str],
        collections.abc.Callable[[int], str],
        List[int], List[int], List[str], Dict[str, int], Any,
        Optional[int], int | None, None | int, int | str, str | int,
        int | list[int], Annotated[int, "x"], Annotated[int, "x"],
        Literal["a", "b"], Literal["b", "a"],
        types.SimpleNamespace(), types.SimpleNamespace(),
        types.SimpleNamespace(a=1), types.SimpleNamespace(a=1.0),
        types.SimpleNamespace(__origin__=list, __args__=(int,)),
        int, str, list, dict, Plain, OddClass, PLAIN, Plain(),
        Always(), Declines(1), Declines(1), Declines(2), Sub(1),
        None, 1, 5, 1.0, "a", b"a", (1,), (int,), [1], {}, set(), len, ...,
        NotImplemented,
    ]


def eq(a, b):
    return a == b


def ne(a, b):
    return a != b


class Compare(unittest.TestCase):
    def test_every_pair(self):
        xs = objects()
        # The pairs that are equal (each also with itself), by position.
        for i, a in enumerate(xs):
            for j, b in enumerate(xs):
                r = eq(a, b)
                self.assertIs(type(r), bool)
                self.assertEqual(r, eq(b, a), (a, b))
                self.assertEqual(r, not ne(a, b), (a, b))
                in_tuple, in_list = a in (b,), a in [b]
                self.assertEqual(in_tuple, r or a is b, (a, b))
                self.assertEqual(in_list, in_tuple)

    def test_equal_by_parts(self):
        same = [
            (dict[str, int], dict[str, int]),
            (list[list[int]], list[list[int]]),
            (int | None, Optional[int]),
            (int | str, str | int),
            (list[int] | None, None | list[int]),
            (Literal["a", "b"], Literal["b", "a"]),
            (types.SimpleNamespace(a=1), types.SimpleNamespace(a=1.0)),
        ]
        other = [
            (dict[str, int], dict[str, str]),
            (dict[str, int], Dict[str, int]),
            (tuple[int], next(iter(tuple[int]))),
            (list[int], list), (list[int], int | None), (int | None, int),
            (List[int], list), (List[int], list[int]), (list[int], None),
            (list[int], (int,)), (types.SimpleNamespace(), {}),
        ]
        for _ in range(N):
            for a, b in same:
                self.assertTrue(a == b)
                self.assertFalse(a != b)
            for a, b in other:
                self.assertFalse(a == b)
                self.assertTrue(b != a)

    def test_hash_and_tables(self):
        keys = [dict[str, int], list[int], List[int], int | None, int | str,
                int, list[list[int]], tuple[int, ...], (list[int], 3)]
        table = {k: i for i, k in enumerate(keys)}
        again = [dict[str, int], list[int], List[int], Optional[int],
                 str | int, int, list[list[int]], tuple[int, ...],
                 (list[int], 3)]
        names = set(keys)
        frozen = frozenset(keys)
        for _ in range(N):
            for i, k in enumerate(again):
                self.assertEqual(table[k], i)
                self.assertEqual(table.get(k), i)
                self.assertEqual(hash(k), hash(keys[i]))
                self.assertIn(k, names)
                self.assertIn(k, frozen)
            self.assertNotIn(dict[str, str], table)
            self.assertNotIn(int | bytes, names)
            self.assertIsNone(table.get(list[str]))
            self.assertNotIn((list[str], 3), table)
        self.assertEqual(hash(int | str), hash(frozenset((int, str))))
        self.assertEqual(hash(list[int]), hash(list) ^ hash((int,)))
        with self.assertRaises(TypeError):
            hash(types.SimpleNamespace())
        with self.assertRaises(TypeError):
            hash(list[[]])

    def test_declining_methods(self):
        a, b, c, s = Declines(1), Declines(2), Declines([1]), Sub(1)
        for _ in range(N):
            self.assertFalse(a == int)
            self.assertTrue(a != int)
            self.assertFalse(int == a)
            self.assertFalse(a in (int, list, b, None, "a", dict[str, int]))
            self.assertTrue(a in (int, s))
            self.assertTrue(s in [b, a])
            self.assertFalse(int in (a, b))
            self.assertFalse(PLAIN in (a, b, int, 5))
            self.assertTrue(PLAIN in (a, b, int, PLAIN))
            self.assertFalse(c in (a, b))
            self.assertTrue(5 in (a, OddClass))
            self.assertTrue(list in (a, Always()))

    def test_the_method_is_asked_once(self):
        calls = []

        class Counts:
            def __eq__(self, other):
                calls.append(other)
                return NotImplemented

        x = Counts()
        for _ in range(N):
            self.assertFalse(x == int)
            self.assertFalse(int in (x,))
            self.assertFalse(x in (list,))
            self.assertTrue(x != list[int])
        self.assertEqual(calls, [int, int, list, list[int]] * N)

    def test_eq_assigned_later(self):
        class C:
            pass

        x = C()

        def probe():
            return x == int, x in (int, list), dict[str, int] == x

        for _ in range(N):
            self.assertEqual(probe(), (False, False, False))
        C.__eq__ = lambda self, other: True
        self.assertEqual(probe(), (True, True, True))
        C.__eq__ = lambda self, other: NotImplemented
        self.assertEqual(probe(), (False, False, False))


class MetaHook(unittest.TestCase):
    def test_class_getattr(self):
        class Meta(type):
            def __getattr__(cls, name):
                private = cls.__dict__.get("private")
                if private and name in private:
                    return private[name]
                raise AttributeError(name)

        class C(metaclass=Meta):
            private = {"a": 1}
            x = 2

        class D(C):
            private = {}

        for _ in range(N):
            self.assertEqual((C.a, C.x, D.x), (1, 2, 2))
            self.assertEqual(getattr(C, "zork", 3), 3)
            self.assertFalse(hasattr(D, "a"))
            self.assertIs(C.__name__, C.__name__)
            self.assertIsNone(getattr(C, "__get_schema__", None))
        with self.assertRaises(AttributeError) as e:
            D.a
        self.assertEqual(e.exception.args, ("a",))
        self.assertIsNone(e.exception.__context__)
        self.assertEqual((e.exception.name, e.exception.obj), ("a", D))
        D.a = 9
        self.assertEqual(D.a, 9)
        Meta.b = 7
        self.assertEqual(D.b, 7)

    def test_hook_that_calls_back(self):
        class Meta(type):
            def __getattr__(cls, name):
                if name == "loop":
                    return cls.other
                return (cls.__name__, name)

        class C(metaclass=Meta):
            pass

        for _ in range(N):
            self.assertEqual(C.loop, ("C", "other"))
            self.assertEqual(C.__zork__, ("C", "__zork__"))

    def test_slots_with_getattr(self):
        class Config:
            __slots__ = ("values", "late")

            def __init__(self, values):
                self.values = values

            def __getattr__(self, name):
                try:
                    return self.values[name]
                except KeyError:
                    if name in ("late", "title"):
                        return "default"
                    raise AttributeError(name) from None

        c = Config({"extra": 1})
        for i in range(N):
            self.assertEqual((c.extra, c.title, c.late), (1, "default", "default"))
            self.assertFalse(hasattr(c, "zork"))
        c.late = 5
        self.assertEqual(c.late, 5)
        del c.late
        self.assertEqual(c.late, "default")


if __name__ == "__main__":
    unittest.main()
