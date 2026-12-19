"""`match` statements keep to compiled code.

The pattern-matching instructions (`MATCH_SEQUENCE`, `MATCH_MAPPING`,
`GET_LEN`, `MATCH_KEYS`, `MATCH_CLASS`) used to leave compiled code at
every pattern. Their plain cases now run there. These tests run each kind
of pattern in loops hot enough to be compiled and pin the results,
including every case that still has to take the full handler: user
sequence and mapping classes, properties, `__getattr__`, slots, metaclass
instance checks, and the errors a class pattern raises.
"""

import collections
import collections.abc
import dataclasses
import typing
import unittest

N = 400


@dataclasses.dataclass
class Point:
    x: int
    y: int = 0


class Shape:
    __match_args__ = ("kind", "size")

    def __init__(self, kind, size):
        self.kind = kind
        self.size = size


class Slotted:
    __slots__ = ("a", "b")
    __match_args__ = ("a", "b")

    def __init__(self, a, b):
        self.a = a
        self.b = b


class Computed:
    __match_args__ = ("double",)

    def __init__(self, v):
        self.v = v

    @property
    def double(self):
        return self.v * 2


class Lazy:
    def __getattr__(self, name):
        if name == "ghost":
            return "boo"
        raise AttributeError(name)


class MyInt(int):
    pass


class Seq(collections.abc.Sequence):
    def __init__(self, items):
        self.items = list(items)
        self.len_calls = 0

    def __len__(self):
        self.len_calls += 1
        return len(self.items)

    def __getitem__(self, i):
        return self.items[i]


class Map(collections.abc.Mapping):
    def __init__(self, d):
        self.d = dict(d)

    def __getitem__(self, k):
        return self.d[k]

    def __iter__(self):
        return iter(self.d)

    def __len__(self):
        return len(self.d)


def classify_value(v):
    match v:
        case 0:
            return "zero"
        case 1 | 2:
            return "small"
        case "a":
            return "letter"
        case None:
            return "none"
        case True:
            return "true"
        case _:
            return "other"


def classify_seq(s):
    match s:
        case []:
            return "empty"
        case [x]:
            return ("one", x)
        case [x, y]:
            return ("two", x, y)
        case [x, *rest, z]:
            return ("many", x, len(rest), z)
        case _:
            return "not a sequence"


def classify_map(m):
    match m:
        case {"kind": "a", "value": v}:
            return ("a", v)
        case {"kind": k, **rest}:
            return ("kind", k, sorted(rest))
        case {1: one}:
            return ("int key", one)
        case {}:
            return "mapping"
        case _:
            return "not a mapping"


def classify_obj(o):
    match o:
        case Point(x=0, y=0):
            return "origin"
        case Point(x=0, y=y):
            return ("on y", y)
        case Point(x, y) if x == y:
            return ("diagonal", x)
        case Point():
            return "point"
        case Shape("sq", size):
            return ("square", size)
        case Shape(kind=k) if k.startswith("c"):
            return ("round", k)
        case Slotted(a, b):
            return ("slotted", a, b)
        case Computed(d):
            return ("computed", d)
        case Lazy(ghost=g):
            return ("lazy", g)
        case _:
            return "unknown"


def classify_builtin(v):
    match v:
        case bool(b):
            return ("bool", b)
        case MyInt(n):
            return ("myint", int(n))
        case int(n) if n > 5:
            return ("big", n)
        case int():
            return "int"
        case str() as s:
            return ("str", len(s))
        case float(f):
            return ("float", f)
        case bytes(b):
            return ("bytes", b)
        case list(xs) | tuple(xs):
            return ("seq", len(xs))
        case dict(d):
            return ("dict", len(d))
        case _:
            return "other"


class Patterns(unittest.TestCase):
    def repeat(self, fn, inputs, expected):
        for _ in range(N):
            got = [fn(v) for v in inputs]
        self.assertEqual(got, expected)

    def test_literals(self):
        self.repeat(
            classify_value,
            [0, 1, 2, "a", None, True, False, 3.5, "b", 0.0],
            ["zero", "small", "small", "letter", "none", "small", "zero", "other", "other", "zero"],
        )

    def test_sequences(self):
        seq = Seq([7, 8, 9])
        self.repeat(
            classify_seq,
            [[], (), [1], (1, 2), [1, 2, 3, 4], "ab", b"ab", {1, 2}, range(2), seq, iter([1])],
            [
                "empty",
                "empty",
                ("one", 1),
                ("two", 1, 2),
                ("many", 1, 2, 4),
                "not a sequence",
                "not a sequence",
                "not a sequence",
                ("two", 0, 1),
                ("many", 7, 1, 9),
                "not a sequence",
            ],
        )
        self.assertGreater(seq.len_calls, 0)

    def test_mappings(self):
        counted = collections.defaultdict(list, kind="b")
        self.repeat(
            classify_map,
            [
                {"kind": "a", "value": 3},
                {"kind": "b", "extra": 1, "more": 2},
                {1: "one"},
                {},
                [],
                Map({"kind": "a", "value": 9}),
                collections.OrderedDict(kind="z"),
                counted,
                {"value": 1},
            ],
            [
                ("a", 3),
                ("kind", "b", ["extra", "more"]),
                ("int key", "one"),
                "mapping",
                "not a mapping",
                ("a", 9),
                ("kind", "z", []),
                ("kind", "b", []),
                "mapping",
            ],
        )
        self.assertEqual(dict(counted), {"kind": "b"})

    def test_classes(self):
        self.repeat(
            classify_obj,
            [
                Point(0),
                Point(0, 5),
                Point(3, 3),
                Point(1, 2),
                Shape("sq", 4),
                Shape("circle", 1),
                Shape("tri", 3),
                Slotted(1, 2),
                Computed(21),
                Lazy(),
                object(),
                5,
            ],
            [
                "origin",
                ("on y", 5),
                ("diagonal", 3),
                "point",
                ("square", 4),
                ("round", "circle"),
                "unknown",
                ("slotted", 1, 2),
                ("computed", 42),
                ("lazy", "boo"),
                "unknown",
                "unknown",
            ],
        )

    def test_builtin_classes(self):
        self.repeat(
            classify_builtin,
            [True, MyInt(3), 9, 2, "abc", 1.5, b"x", [1, 2], (1,), {"k": 1}, None, {1}],
            [
                ("bool", True),
                ("myint", 3),
                ("big", 9),
                "int",
                ("str", 3),
                ("float", 1.5),
                ("bytes", b"x"),
                ("seq", 2),
                ("seq", 1),
                ("dict", 1),
                "other",
                "other",
            ],
        )

    def test_missing_and_deleted_attributes(self):
        def read(o):
            match o:
                case Shape(kind=k, size=s):
                    return (k, s)
                case Shape():
                    return "partial"
            return None

        whole, partial = Shape("a", 1), Shape("b", 2)
        del partial.size
        for _ in range(N):
            got = (read(whole), read(partial))
        self.assertEqual(got, (("a", 1), "partial"))
        whole.size = 10
        self.assertEqual(read(whole), ("a", 10))
        Shape.size = "class default"
        try:
            self.assertEqual(read(partial), ("b", "class default"))
        finally:
            del Shape.size

    def test_instance_checks_through_metaclasses(self):
        class Sized(collections.abc.Sized):
            def __len__(self):
                return 3

        @typing.runtime_checkable
        class Named(typing.Protocol):
            name: str

        class WithName:
            name = "n"

        def probe(o):
            match o:
                case collections.abc.Sized():
                    return "sized"
                case Named():
                    return "named"
            return "neither"

        for _ in range(N // 4):
            got = [probe(v) for v in ([1], Sized(), WithName(), 5)]
        self.assertEqual(got, ["sized", "sized", "named", "neither"])

    def test_class_pattern_errors(self):
        class NoArgs:
            pass

        class BadArgs:
            __match_args__ = ["a"]

        def positional(o):
            match o:
                case NoArgs(x):
                    return x

        def bad(o):
            match o:
                case BadArgs(x):
                    return x

        def twice(o):
            match o:
                case Shape(k, kind=again):
                    return k, again

        def too_many(o):
            match o:
                case Shape(a, b, c):
                    return a

        def not_a_class(o, target):
            match o:
                case target():
                    return True

        for _ in range(3):
            with self.assertRaises(TypeError):
                positional(NoArgs())
            with self.assertRaises(TypeError):
                bad(BadArgs())
            with self.assertRaises(TypeError):
                twice(Shape("a", 1))
            with self.assertRaises(TypeError):
                too_many(Shape("a", 1))
            with self.assertRaises(TypeError):
                not_a_class(1, 5)
        self.assertIsNone(positional(5))

    def test_duplicate_value_keys(self):
        class K:
            A = "k"
            B = "k"

        def probe(m):
            match m:
                case {K.A: a, K.B: b}:
                    return a, b

        # (A subject with fewer keys than the pattern fails its length
        # check before the keys are looked at.)
        self.assertIsNone(probe({"k": 1}))
        for _ in range(3):
            with self.assertRaises(ValueError):
                probe({"k": 1, "j": 2})

    def test_nested_patterns_and_captures(self):
        def walk(node):
            match node:
                case {"op": "add", "args": [left, right]}:
                    return walk(left) + walk(right)
                case {"op": "neg", "args": [inner]}:
                    return -walk(inner)
                case {"value": int(v) | float(v)}:
                    return v
                case [Point(x=x), Point(x=x2)] as pair:
                    return x + x2 + len(pair)
                case _:
                    raise ValueError(node)

        tree = {
            "op": "add",
            "args": [
                {"op": "neg", "args": [{"value": 2}]},
                {"op": "add", "args": [{"value": 1.5}, {"value": 4}]},
            ],
        }
        for _ in range(N):
            got = (walk(tree), walk([Point(1), Point(2)]))
        self.assertEqual(got, (3.5, 5))

    def test_subject_changes_between_iterations(self):
        def kind(v):
            match v:
                case [a, b]:
                    return "pair"
                case {"a": _}:
                    return "map"
                case Point(x=0):
                    return "point0"
                case str():
                    return "str"
            return "none"

        items = [[1, 2], {"a": 1}, Point(0), "s", 3, (1, 2), {"b": 1}, Point(1)]
        for _ in range(N):
            got = [kind(v) for v in items]
        self.assertEqual(got, ["pair", "map", "point0", "str", "none", "pair", "none", "none"])


if __name__ == "__main__":
    unittest.main()
