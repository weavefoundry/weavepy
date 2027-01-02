"""Equality, membership, and ordering between values of every kind.

Two values are equal exactly when they stand in the same group below. Every
operator and container lookup that asks for equality has to agree, in code
run often, whatever the two kinds are.
"""

import array
import collections
import datetime
import decimal
import enum
import fractions
import types
import unittest

Pair = collections.namedtuple("Pair", "a b")


class Level(enum.IntEnum):
    ONE = 1


class Color(enum.Enum):
    RED = 1


class Number(int):
    pass


class Text(str):
    pass


class Items(list):
    pass


class Table(dict):
    pass


class Queue(collections.deque):
    pass


class Plain:
    pass


def function():
    pass


D = datetime.datetime
GROUPS = [
    [1, True, 1.0, 1 + 0j, decimal.Decimal(1), fractions.Fraction(1),
     Number(1), Level.ONE],
    [2, 2.0, Number(2), decimal.Decimal("2.0")],
    [1 << 80, float(1 << 80), Number(1 << 80)],
    [1.5, fractions.Fraction(3, 2), decimal.Decimal("1.5")],
    [2j],
    [None],
    ["ab", Text("ab")],
    ["h\u00e9"],
    [b"ab", bytearray(b"ab"), memoryview(b"ab")],
    [(1, 2), Pair(1, 2)],
    [(1, 2.5)],
    [[1, 2], Items([1, 2])],
    [[[1], {"a": (1, 2)}]],
    [{"a": 1}, Table(a=1), collections.Counter("a"),
     collections.OrderedDict(a=1), collections.defaultdict(int, a=1),
     types.MappingProxyType({"a": 1})],
    [{"a": 2}],
    [{1, 2}, frozenset([1, 2]), {1: 0, 2: 0}.keys()],
    [{("a", 1)}, {"a": 1}.items()],
    [collections.deque([1, 2]), collections.deque([1, 2], 5),
     Queue([1, 2])],
    [collections.deque([1, 2, 3])],
    [collections.deque(["ab"])],
    [array.array("i", [1, 2]), array.array("d", [1.0, 2.0])],
    [array.array("i", [1, 2, 3])],
    [range(0, 3), range(0, 3, 1)],
    [slice(1, 2)],
    [slice(1, 2, 1)],
    [D(2020, 1, 2, 3)],
    [datetime.date(2020, 1, 2)],
    [datetime.timedelta(1), datetime.timedelta(hours=24)],
    [datetime.time(3, 4)],
    [Color.RED],
    [Plain()],
    [Plain()],
    [function],
    [len],
    [int],
    [Plain],
    [{"a": 1}.values()],
    [types.SimpleNamespace(a=1), types.SimpleNamespace(a=1)],
    [Ellipsis],
]

VALUES = [(v, g) for g, group in enumerate(GROUPS) for v in group]


def eq(a, b):
    return a == b


def ne(a, b):
    return a != b


def in_list(a, b):
    return a in [None, b] if a is not None else a in [0, b]


def in_tuple(a, b):
    return a in (b,)


def in_deque(a, queue):
    return a in queue


def find(xs, a):
    try:
        return xs.index(a)
    except ValueError:
        return -1


def count(xs, a):
    return xs.count(a)


def drop(xs, a):
    xs = list(xs)
    try:
        xs.remove(a)
    except ValueError:
        pass
    return len(xs)


def branch(a, b):
    if a == b:
        return "same"
    return "other"


class EqualityTest(unittest.TestCase):
    def pairs(self):
        # (An ordered dict's items view, a deque, and their like take part
        # as both operands.)
        for a, g in VALUES:
            for b, h in VALUES:
                yield a, b, g == h

    def test_every_pair(self):
        for _ in range(4):
            for a, b, same in self.pairs():
                if eq(a, b) is not same or ne(a, b) is same:
                    self.fail(f"{a!r} == {b!r}: {eq(a, b)}, {ne(a, b)}")
                if branch(a, b) != ("same" if same else "other"):
                    self.fail(f"branch on {a!r} == {b!r}")

    def test_membership(self):
        for _ in range(3):
            for a, b, same in self.pairs():
                got = (
                    in_list(a, b),
                    in_tuple(a, b),
                    in_deque(a, collections.deque([b])),
                )
                if got != (same, same, same):
                    self.fail(f"{a!r} in a container of {b!r}: {got}")

    def test_list_methods(self):
        for _ in range(3):
            for a, b, same in self.pairs():
                xs = ["nothing like it", b]
                got = find(xs, a), count(xs, a), drop(xs, a)
                want = (1, 1, 1) if same else (-1, 0, 2)
                if got != want:
                    self.fail(f"{a!r} in {xs!r}: {got}")
                got = find(tuple(xs), a), count(tuple(xs), a)
                if got != want[:2]:
                    self.fail(f"{a!r} in tuple {xs!r}: {got}")

    def test_one_site_at_a_time(self):
        # One pair of kinds at a compiled site of its own.
        for a, b, same in self.pairs():
            if (id(a) ^ id(b)) >> 4 & 7:
                continue
            ns = {}
            exec("def f(a, b): return a == b, a in [b], (a,) == (b,)", ns)
            f = ns["f"]
            for _ in range(70):
                got = f(a, b)
            self.assertEqual(got, (same, same, same), (a, b))

    def test_ordering(self):
        rows = [
            (array.array("i", [1, 2]), array.array("i", [1, 3])),
            (array.array("i", [1]), array.array("i", [1, 0])),
            (collections.deque([1]), collections.deque([2])),
            (Pair(1, 2), Pair(1, 3)),
            (Pair(1, 2), (2,)),
            (Items([1]), Items([1, 1])),
            (Text("a"), "b"),
            (frozenset([1]), {1, 2}),
            ({1: 0}.keys(), {1, 2}),
            (slice(1, 2, 0), slice(1, 3, 0)),
            (Level.ONE, 2.5),
            (D(2020, 1, 1), D(2020, 1, 2)),
            (decimal.Decimal(1), 2),
            (b"a", b"b"),
            (bytearray(b"a"), b"b"),
        ]

        def order(a, b):
            return a < b, a <= b, a > b, a >= b

        for a, b in rows:
            for _ in range(120):
                self.assertEqual(order(a, b), (True, True, False, False))
                self.assertEqual(order(b, a), (False, False, True, True))
        for a, b in [
            (array.array("i"), [1]),
            (collections.deque(), []),
            ({}, {}),
            (types.MappingProxyType({}), types.MappingProxyType({})),
            (None, None),
            ("a", b"a"),
            (D(2020, 1, 1), datetime.date(2020, 1, 1)),
        ]:
            for _ in range(70):
                with self.assertRaises(TypeError):
                    order(a, b)

    def test_methods_come_first(self):
        calls = []

        class Noisy:
            def __init__(self, name, answer):
                self.name = name
                self.answer = answer

            def __eq__(self, other):
                calls.append(self.name)
                return self.answer

        class NoisyQueue(collections.deque):
            def __eq__(self, other):
                calls.append("queue")
                return "odd"

        yes = Noisy("yes", True)
        pass_on = Noisy("pass", NotImplemented)
        others = [collections.deque([1]), array.array("i", [1]), slice(1),
                  {"a": 1}.items(), b"x", "x"]

        def run(a, b):
            return a == b, a in [b], b in [a]

        for _ in range(80):
            for other in others:
                calls.clear()
                self.assertEqual(run(yes, other), (True, True, True))
                self.assertEqual(calls, ["yes"] * 3)
                calls.clear()
                self.assertEqual(run(pass_on, other), (False, False, False))
                self.assertEqual(calls, ["pass"] * 3)
            q = NoisyQueue([1])
            calls.clear()
            self.assertEqual(q == collections.deque([1]), "odd")
            self.assertEqual(collections.deque([1]) == q, "odd")
            self.assertEqual(calls, ["queue"] * 2)
            # Items decide through their own methods, in order.
            calls.clear()
            a = collections.deque([Noisy("a", True), Noisy("b", False), yes])
            b = collections.deque([1, 2, 3])
            self.assertFalse(a == b)
            self.assertEqual(calls[:2], ["a", "b"])

    def test_nan_and_identity(self):
        nan = float("nan")

        def run(make):
            return make(nan) == make(nan), make(nan) == make(float("nan"))

        for _ in range(80):
            self.assertEqual(run(lambda x: collections.deque([x])),
                             (True, False))
            self.assertEqual(run(lambda x: [x]), (True, False))
            self.assertEqual(run(lambda x: slice(x)), (True, False))
            self.assertEqual(run(lambda x: {1: x}.items()), (True, False))
            self.assertEqual(
                run(lambda x: array.array("d", [x])), (False, False)
            )


class FrozenKeyTest(unittest.TestCase):
    def test_frozensets_as_keys(self):
        def run(keys):
            d = {}
            for k in keys:
                d[k] = d.get(k, 0) + 1
            return d, [k in d for k in keys], [d[k] for k in keys]

        keys = [
            frozenset([1, 2]), frozenset([2, 1]), frozenset(), frozenset("a"),
            frozenset([(1, "x"), None]), frozenset([frozenset([1])]),
            frozenset([1.0, 2.0]), frozenset([True, 2]),
        ]
        for _ in range(90):
            d, found, values = run(keys)
            self.assertEqual(len(d), 5)
            self.assertTrue(all(found))
            self.assertEqual(values, [4, 4, 1, 1, 1, 1, 4, 4])
            self.assertNotIn(frozenset([3]), d)
            self.assertEqual({frozenset([1]), frozenset([1])},
                             {frozenset([1])})

    def test_items_with_methods(self):
        class Key:
            def __init__(self, n):
                self.n = n

            def __hash__(self):
                return 7

            def __eq__(self, other):
                return isinstance(other, Key) and self.n == other.n

        def run(a, b, c):
            d = {a: 1}
            d[b] = 2
            return len(d), d.get(c), c in d

        for _ in range(90):
            a, b = frozenset([Key(1)]), frozenset([Key(1)])
            self.assertEqual(run(a, b, frozenset([Key(2)])), (1, None, False))
            self.assertEqual(run(a, frozenset([Key(2)]), b), (2, 1, True))


if __name__ == "__main__":
    unittest.main()
