"""Named tuples, and classes with a __new__, made from keywords and
mappings, and the errors when those don't fit."""

import collections
import functools
import typing
import unittest
import weakref

Row = collections.namedtuple("Row", "a b c", defaults=(7,))


class Typed(typing.NamedTuple):
    a: int
    b: int = 5


class Total(Row):
    __slots__ = ()

    def total(self):
        return self.a + self.b + self.c


class Seen(Row):
    def __init__(self, *args, **kwargs):
        self.seen = args, tuple(kwargs.items())


class Chained(Row):
    def __new__(cls, a, b=2, **rest):
        return super().__new__(cls, a, b, **rest)


class Parts:
    def __new__(cls, *parts, **names):
        self = object.__new__(cls)
        self.parts = parts
        self.names = names
        return self


class Both:
    def __new__(cls, a=1, **names):
        self = object.__new__(cls)
        self.new = a, tuple(names.items())
        return self

    def __init__(self, a=1, **names):
        self.init = a, tuple(names.items())


class Another:
    def __new__(cls, a, *, k=3):
        return a, k


class Text(str):
    pass


class Mapped(dict):
    pass


def from_mapping(cls, d):
    return cls(**d)


def from_both(cls, items, d):
    return cls(*items, **d)


def by_name(cls, x):
    return cls(a=x, b=2)


def half_by_name(cls, x):
    return cls(x, b=2)


def told(f, *args):
    try:
        r = f(*args)
    except TypeError as e:
        return str(e)
    if isinstance(r, Parts):
        return "Parts", r.parts, r.names
    if isinstance(r, Both):
        return "Both", r.new, r.init
    if isinstance(r, Seen):
        return "Seen", tuple(r), r.seen
    return type(r).__name__, r


class RecordTests(unittest.TestCase):
    def check(self, want, f, *args):
        for _ in range(400):
            self.assertEqual(told(f, *args), want)

    def test_named_tuples(self):
        d = {"a": 1, "b": 2}
        full = {"c": 3, "b": 2, "a": 1}
        for cls in (Row, Total, Chained):
            name = cls.__name__
            self.check((name, (1, 2, 7)), from_mapping, cls, d)
            self.check((name, (1, 2, 3)), from_mapping, cls, full)
            self.check((name, (1, 2, 7)), from_mapping, cls, Mapped(d))
            self.check((name, (8, 2, 9)), from_both, cls, (8,),
                       {"c": 9, "b": 2})
            self.check((name, (5, 2, 7)), by_name, cls, 5)
            self.check((name, (5, 2, 7)), half_by_name, cls, 5)
        self.check(("Typed", (1, 5)), from_mapping, Typed, {"a": 1})
        self.check(("Row", (1, 2, 7)), from_mapping, Row,
                   {Text("a"): 1, "b": 2})
        self.check(("Seen", (1, 2, 7), ((), (("a", 1), ("b", 2)))),
                   from_mapping, Seen, d)

    def test_other_classes(self):
        d = {"a": 1, "k": 9}
        self.check(("Parts", (), d), from_mapping, Parts, d)
        self.check(("Parts", (4, 5), d), from_both, Parts, (4, 5), d)
        self.check(("Both", (1, (("k", 9),)), (1, (("k", 9),))),
                   from_mapping, Both, d)
        self.check(("Both", (4, (("k", 9),)), (4, (("k", 9),))),
                   from_both, Both, (4,), {"k": 9})
        self.check(("tuple", (1, 9)), from_mapping, Another, d)

    def test_keywords_are_the_call_s_own(self):
        d = {"z": 1}
        for _ in range(400):
            made = from_mapping(Parts, d)
            self.assertIsNot(made.names, d)
            made.names["y"] = 2
            self.assertEqual(d, {"z": 1})

    def test_errors(self):
        new = "Row.__new__() "
        self.check(new + "missing 1 required positional argument: 'b'",
                   from_mapping, Row, {"a": 1})
        self.check(new + "got an unexpected keyword argument 'd'",
                   from_mapping, Row, {"a": 1, "b": 2, "d": 4})
        self.check(new + "got multiple values for argument 'a'",
                   from_both, Row, (8,), {"a": 1, "b": 2})
        self.check(new + "takes from 3 to 4 positional arguments but 5 were "
                   "given", from_both, Row, (1, 2, 3, 4), {})
        self.check("Another.__new__() got an unexpected keyword argument "
                   "'q'", from_mapping, Another, {"a": 1, "q": 2})
        for _ in range(400):
            with self.assertRaises(TypeError):
                from_mapping(Row, {1: 2})

    def test_errors_name_the_function(self):
        def inner(a, b=1, /, c=2, *, k=3):
            pass

        @functools.wraps(inner)
        def outer(a):
            pass

        inner.__qualname__ = "renamed"
        name = outer.__qualname__
        for f, args, names, want in (
            (inner, (1, 2, 3, 4), {}, "renamed() takes from 1 to 3 "
             "positional arguments but 4 were given"),
            (inner, (1, 2, 3), {"c": 1},
             "renamed() got multiple values for argument 'c'"),
            (inner, (1,), {"b": 1}, "renamed() got some positional-only "
             "arguments passed as keyword arguments: 'b'"),
            (inner, (1,), {"q": 1},
             "renamed() got an unexpected keyword argument 'q'"),
            (outer, (1, 2), {},
             name + "() takes 1 positional argument but 2 were given"),
        ):
            for _ in range(200):
                with self.assertRaises(TypeError) as caught:
                    f(*args, **names)
                self.assertEqual(str(caught.exception), want)

    def test_replaced_defaults(self):
        Local = collections.namedtuple("Local", "a b", defaults=(1, 2))
        for _ in range(600):
            self.assertEqual(from_mapping(Local, {}), (1, 2))
            self.assertEqual(by_name(Local, 4), (4, 2))
        Local.__new__.__defaults__ = (3, 4)
        for _ in range(600):
            self.assertEqual(from_mapping(Local, {}), (3, 4))
            self.assertEqual(from_mapping(Local, {"b": 9}), (3, 9))

    def test_lifetimes(self):
        class Thing:
            pass

        for cls in (Row, Parts, Both):
            for _ in range(400):
                thing = Thing()
                gone = weakref.ref(thing)
                made = from_mapping(cls, {"a": thing, "b": 1})
                del thing
                self.assertIsNotNone(gone())
                del made
                self.assertIsNone(gone())


if __name__ == "__main__":
    unittest.main()
