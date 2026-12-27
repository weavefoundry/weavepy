"""Copies of dates, namespaces, named tuples, slotted objects, and instances
of subclasses of the built-in types; and keys whose parts are such values."""

import collections
import copy
import dataclasses
import datetime
import decimal
import enum
import fractions
import pickle
import types
import unittest

ROUNDS = 300

Pair = collections.namedtuple("Pair", "a b")
date = datetime.date


class Tagged(Pair):
    pass


class Doubling(Pair):
    __slots__ = ()

    def __new__(cls, a, b):
        return super().__new__(cls, a * 2, b)


class Dict(dict):
    pass


class LoudDict(dict):
    def __setitem__(self, key, value):
        super().__setitem__(key, (value, "loud"))


class List(list):
    pass


class LoudList(list):
    def append(self, x):
        super().append((x, "loud"))


class Set(set):
    pass


class CountingSet(set):
    def __init__(self, items=()):
        super().__init__(items)
        self.made = 1


class Frozen(frozenset):
    pass


class Int(int):
    pass


class NextInt(int):
    def __new__(cls, x):
        return super().__new__(cls, x + 1)


class Str(str):
    pass


class Tuple(tuple):
    pass


class Slotted:
    __slots__ = ("a", "__p", "unset")

    def __init__(self, a):
        self.a = a
        self.__p = [a]

    def private(self):
        return self.__p


class SlottedAndMore(Slotted):
    pass


class LoudSlotted(Slotted):
    __slots__ = ("count",)

    def __setattr__(self, name, value):
        object.__setattr__(self, name, value)
        if name != "count":
            object.__setattr__(self, "count", getattr(self, "count", 0) + 1)


class HiddenSlot(Slotted):
    a = property(lambda self: "hidden", lambda self, value: None)


@dataclasses.dataclass(slots=True)
class Record:
    x: object
    y: int = 2


@dataclasses.dataclass(slots=True, frozen=True)
class FrozenRecord:
    x: object
    y: int = 2


@dataclasses.dataclass(slots=True, frozen=True)
class FrozenRecord3(FrozenRecord):
    z: object = None


class Namespace(types.SimpleNamespace):
    pass


class Equal:
    def __init__(self, v):
        self.v = v

    def __eq__(self, other):
        return isinstance(other, Equal) and self.v == other.v

    def __hash__(self):
        return hash(self.v)


class Level(enum.IntEnum):
    LOW = 1


class Copies(unittest.TestCase):
    def each_time(self, check):
        for _ in range(ROUNDS):
            check()

    def test_dates_and_times(self):
        zone = datetime.timezone(datetime.timedelta(hours=2), "two")
        values = [
            date(2020, 1, 2),
            date.min,
            datetime.datetime(2020, 1, 2, 3, 4, 5, 6),
            datetime.datetime(2020, 1, 2, 3, fold=1, tzinfo=zone),
            datetime.datetime.max,
            datetime.time(1, 2, 3, 4, fold=1),
            datetime.time(1, tzinfo=zone),
            datetime.timedelta(-1, 5, 7),
            datetime.timedelta.max,
        ]

        def check():
            for v in values:
                for f in (copy.copy, copy.deepcopy):
                    c = f(v)
                    self.assertIs(type(c), type(v))
                    self.assertEqual(c, v)
                    self.assertEqual(repr(c), repr(v))
                    self.assertEqual(getattr(c, "fold", 0), getattr(v, "fold", 0))
            self.assertIs(copy.copy(values[3]).tzinfo, zone)
            self.assertEqual(copy.deepcopy(values[3]).tzinfo, zone)
            self.assertIs(copy.copy(datetime.timezone.utc), datetime.timezone.utc)

        self.each_time(check)

    def test_a_shared_date_stays_shared(self):
        day = date(2020, 1, 1)

        def check():
            a, b, (c, _) = copy.deepcopy([day, day, Pair(day, 1)])
            self.assertIs(a, b)
            self.assertIs(a, c)
            self.assertEqual(a, day)

        self.each_time(check)

    def test_numbers(self):
        third = fractions.Fraction(1, 3)
        price = decimal.Decimal("1.50")

        def check():
            for f in (copy.copy, copy.deepcopy):
                self.assertIs(f(third), third)
                self.assertIs(f(price), price)
            self.assertIs(copy.deepcopy([price])[0], price)

        self.each_time(check)

    def test_named_tuples(self):
        inner = [2]
        pair, tagged = Pair(1, inner), Tagged(1, inner)
        tagged.tag = inner
        flat = Pair(1, "x")

        def check():
            c, d = copy.copy(pair), copy.deepcopy(pair)
            self.assertEqual((c, d), (pair, pair))
            self.assertIs(type(d), Pair)
            self.assertIs(c.b, inner)
            self.assertIsNot(d.b, inner)
            c, d = copy.copy(tagged), copy.deepcopy(tagged)
            self.assertIs(type(d), Tagged)
            self.assertIs(c.tag, inner)
            self.assertIs(d.tag, d.b)
            self.assertIsNot(d.tag, inner)
            self.assertEqual(copy.deepcopy([flat, flat]), [flat, flat])
            self.assertEqual(tuple(copy.copy(Doubling(1, 2))), (4, 2))

        self.each_time(check)

    def test_subclasses_of_the_containers(self):
        inner = [1]
        d, l, s, f, t = Dict(k=inner), List([inner]), Set({1}), Frozen({1}), Tuple((inner,))
        for v in (d, l, s, f, t):
            v.note = inner

        def check():
            for v in (d, l, s, f, t):
                c, e = copy.copy(v), copy.deepcopy(v)
                self.assertIs(type(c), type(v))
                self.assertIs(type(e), type(v))
                self.assertEqual((c, e), (v, v))
                self.assertIsNot(c, v)
                self.assertIs(c.note, inner)
                self.assertIsNot(e.note, inner)
                self.assertEqual(e.note, inner)
            self.assertIs(copy.copy(d)["k"], inner)
            e = copy.deepcopy(d)
            self.assertIs(e["k"], e.note)
            c = copy.copy(d)
            c["new"] = 1
            self.assertNotIn("new", d)

        self.each_time(check)

    def test_methods_of_the_program(self):
        def check():
            # (The copy's own methods put the items in.)
            loud = dict.__new__(LoudDict)
            dict.__setitem__(loud, "a", 1)
            self.assertEqual(dict(copy.copy(loud)), {"a": (1, "loud")})
            self.assertEqual(copy.copy(CountingSet({3})).made, 1)
            self.assertEqual(int(copy.copy(NextInt(5))), 7)

        self.each_time(check)

    def test_subclasses_of_numbers_and_text(self):
        n, s = Int(5), Str("ab")
        n.note = s.note = [1]

        def check():
            for v in (n, s):
                c, d = copy.copy(v), copy.deepcopy(v)
                self.assertIs(type(c), type(v))
                self.assertEqual((c, d), (v, v))
                self.assertIs(c.note, v.note)
                self.assertIsNot(d.note, v.note)
            self.assertIs(copy.copy(Level.LOW), Level.LOW)

        self.each_time(check)

    def test_cycles(self):
        d, l = Dict(), List()
        d["me"] = d
        d.me = d
        l.append(l)
        t = Tuple(([],))
        t[0].append(t)

        def check():
            c = copy.deepcopy(d)
            self.assertIsNot(c, d)
            self.assertIs(c["me"], c)
            self.assertIs(c.me, c)
            c = copy.deepcopy(l)
            self.assertIs(c[0], c)
            c = copy.deepcopy(t)
            self.assertIs(type(c), Tuple)
            self.assertIsNot(c, t)

        self.each_time(check)

    def test_namespaces(self):
        inner = [2]
        ns, sub = types.SimpleNamespace(a=1, b=inner), Namespace(b=inner)

        def check():
            for v in (ns, sub):
                c, d = copy.copy(v), copy.deepcopy(v)
                self.assertIs(type(c), type(v))
                self.assertEqual((c, d), (v, v))
                self.assertIs(c.b, inner)
                self.assertIsNot(d.b, inner)
                c.extra = 1
                self.assertFalse(hasattr(v, "extra"))
            empty = copy.deepcopy(types.SimpleNamespace())
            self.assertEqual(vars(empty), {})

        self.each_time(check)

    def test_slots(self):
        inner = [1]

        def check():
            for cls in (Slotted, SlottedAndMore, LoudSlotted):
                v = cls(inner)
                c, d = copy.copy(v), copy.deepcopy(v)
                self.assertIs(type(c), cls)
                self.assertIs(c.a, inner)
                self.assertIs(c.private(), v.private())
                self.assertEqual(d.a, inner)
                self.assertIsNot(d.a, inner)
                self.assertIs(d.private()[0], d.a)
                self.assertFalse(hasattr(c, "unset"))
                self.assertFalse(hasattr(d, "unset"))
                c.unset = 3
                self.assertFalse(hasattr(v, "unset"))
            v = SlottedAndMore(1)
            v.more = inner
            self.assertIs(copy.copy(v).more, inner)
            self.assertEqual(copy.copy(HiddenSlot(1)).a, "hidden")
            self.assertEqual(copy.copy(HiddenSlot(1)).private(), [1])

        self.each_time(check)

    def test_slotted_dataclasses(self):
        inner = [1]

        def check():
            for v in (Record(inner), FrozenRecord(inner), FrozenRecord3(inner, 3, inner)):
                c, d = copy.copy(v), copy.deepcopy(v)
                self.assertIs(type(c), type(v))
                self.assertEqual((c, d), (v, v))
                self.assertIs(c.x, inner)
                self.assertIsNot(d.x, inner)
            self.assertIs(d.z, d.x)
            with self.assertRaises(dataclasses.FrozenInstanceError):
                c.x = 1

        self.each_time(check)

    def test_a_hook_given_later(self):
        class Plain:
            __slots__ = ("a",)

        class Date2(Dict):
            pass

        p, d = Plain(), Date2(a=1)
        p.a = 1

        def check():
            self.assertEqual(copy.copy(p).a, 1)
            self.assertEqual(copy.copy(d), d)

        self.each_time(check)
        Plain.__copy__ = lambda self: "mine"
        Date2.__deepcopy__ = lambda self, memo: "mine too"
        self.assertEqual(copy.copy(p), "mine")
        self.assertEqual(copy.deepcopy(d), "mine too")
        self.assertEqual(copy.deepcopy([d]), ["mine too"])


class Pickles(unittest.TestCase):
    def test_dates_and_times(self):
        zone = datetime.timezone(datetime.timedelta(hours=2))
        values = [
            date(2020, 12, 31),
            date.max,
            datetime.datetime(2020, 12, 31, 23, 59, 58, 999999),
            datetime.datetime(2020, 1, 2, fold=1),
            datetime.datetime(2020, 1, 2, fold=1, tzinfo=zone),
            datetime.time(1, 2, 3, 4, fold=1),
            datetime.time(23, tzinfo=zone),
            datetime.timedelta(-1, 5, 7),
        ]
        for _ in range(ROUNDS // 10):
            for protocol in range(pickle.HIGHEST_PROTOCOL + 1):
                for v in values:
                    c = pickle.loads(pickle.dumps(v, protocol))
                    self.assertIs(type(c), type(v))
                    self.assertEqual(c, v)
                    # (Protocols 0 to 3 leave a `fold` out.)
                    if protocol > 3:
                        self.assertEqual(getattr(c, "fold", 0), getattr(v, "fold", 0))

    def test_packed_fields_out_of_range(self):
        for _ in range(ROUNDS):
            for packed in (b"\x07\xe4\x0d\x01", b"\x07\xe4\x00\x01", b"\x07\xe4\x01"):
                with self.assertRaises(TypeError):
                    date(packed)
            with self.assertRaises(TypeError):
                datetime.time(b"\x18\x00\x00\x00\x00\x00")
            with self.assertRaises(TypeError):
                datetime.datetime(b"\x07\xe4\x01\x01\x00\x00\x00\x00\x00\x00", 5)
            self.assertEqual(
                datetime.datetime(b"\x07\xe4\x81\x02\x03\x04\x05\x00\x00\x06"),
                datetime.datetime(2020, 1, 2, 3, 4, 5, 6),
            )

    def test_the_order_of_a_repr(self):
        zone = datetime.timezone.utc
        for _ in range(ROUNDS):
            self.assertEqual(
                repr(datetime.datetime(2020, 1, 2, fold=1, tzinfo=zone)),
                "datetime.datetime(2020, 1, 2, 0, 0, fold=1, tzinfo=datetime.timezone.utc)",
            )
            self.assertEqual(
                repr(datetime.time(1, fold=1, tzinfo=zone)),
                "datetime.time(1, 0, tzinfo=datetime.timezone.utc, fold=1)",
            )

    def test_named_tuples_and_subclasses(self):
        d, t = Dict(a=[1]), Tagged(1, [2])
        d.note = t.note = [3]
        values = [
            Pair(1, 2), t, Dict(a=1), d, List([1, [2]]), Set({1, 2}), Frozen({1}),
            Int(5), Int(2**80), Str("ab"), Tuple((1, [2])), Tuple(), [Pair(1, 2)] * 3,
        ]
        for _ in range(ROUNDS // 10):
            for protocol in range(2, pickle.HIGHEST_PROTOCOL + 1):
                for v in values:
                    c = pickle.loads(pickle.dumps(v, protocol))
                    self.assertIs(type(c), type(v))
                    self.assertEqual(c, v)
                    self.assertEqual(getattr(c, "__dict__", 0), getattr(v, "__dict__", 0))

    def test_constructors_given_later(self):
        for protocol in (2, 4, 5):
            data = pickle.dumps([Late(1), LatePair(1, 2)], protocol)
            for _ in range(ROUNDS // 10):
                self.assertEqual(pickle.loads(data), [1, (1, 2)])
            LatePair.__new__ = lambda cls, *args: ("made", *args)
            Late.__new__ = lambda cls, *args: ("made", *args)
            try:
                self.assertEqual(pickle.loads(data), [("made", 1), ("made", 1, 2)])
            finally:
                del Late.__new__, LatePair.__new__


class Late(int):
    pass


class LatePair(Pair):
    pass


class Keys(unittest.TestCase):
    def test_equal_parts(self):
        shapes = [
            lambda x: x,
            lambda x: (1, x),
            lambda x: Pair(1, x),
            lambda x: Tuple((1, x)),
            lambda x: frozenset((x,)),
            lambda x: Frozen((x,)),
            lambda x: Pair(Pair(x, 1), 2),
            lambda x: (Pair(1, x),),
        ]
        leaves = [
            lambda: date(2020, 1, 1),
            lambda: Equal(3),
            lambda: Pair(Equal(1), date(2020, 1, 2)),
        ]
        for _ in range(ROUNDS // 10):
            for shape in shapes:
                for leaf in leaves:
                    a, b = shape(leaf()), shape(leaf())
                    self.assertIsNot(a, b)
                    self.assertEqual(a, b)
                    self.assertIn(a, [b])
                    self.assertIn(a, (b,))
                    self.assertEqual([a].index(b), 0)
                    self.assertEqual((a,).count(b), 1)
                    self.assertEqual({a: 1}.get(b), 1)
                    self.assertIn(a, {b})
                    self.assertEqual(len({a, b}), 1)
                    self.assertEqual(len({a} | {b}), 1)
                    self.assertEqual({a: 1}, {b: 1})
                    self.assertEqual(len(dict([(a, 1), (b, 2)])), 1)
                    self.assertEqual(len(dict.fromkeys([a, b])), 1)
                    d = {a: 1}
                    d[b] = 2
                    self.assertEqual((len(d), d.pop(a)), (1, 2))
                    x = [a]
                    x.remove(b)
                    self.assertEqual(x, [])
                    self.assertEqual(collections.deque([a]).count(b), 1)

    def test_a_key_stays_as_it_was_given(self):
        def kinds(k):
            tables = [{}, Dict(), {Equal(1): 2}, collections.OrderedDict()]
            for t in tables:
                t[k] = 1
            made = [{}, collections.defaultdict(int), collections.Counter()]
            made[0].update([(k, 1)])
            made[1][k] += 1
            made[2][k] += 1
            made += [dict(((k, 1),)), {j: 1 for j in (k,)}]
            return [type(list(t)[-1]) for t in tables + made]

        for k in (True, Level.LOW, Int(1), 1.0, Int(2**70)):
            for _ in range(ROUNDS):
                self.assertEqual(set(kinds(k)), {type(k)})

    def test_keys_that_have_no_hash(self):
        pairs = [([], 1)]
        makers = [
            lambda: dict(pairs),
            lambda: Dict(pairs),
            lambda: collections.defaultdict(int, pairs),
            lambda: collections.OrderedDict(pairs),
            lambda: {}.update(pairs),
            lambda: Dict().update(pairs),
            lambda: Dict().__init__(pairs),
            lambda: {}.__ior__(pairs),
            lambda: Set([[]]),
            lambda: Frozen([[]]),
            lambda: dict.fromkeys([[]]),
            lambda: Dict.fromkeys([[]]),
        ]
        for _ in range(ROUNDS // 10):
            for i, make in enumerate(makers):
                with self.subTest(i=i), self.assertRaises(TypeError) as e:
                    make()
                self.assertIn("unhashable type: 'list'", str(e.exception))

    def test_tuple_takes_one_argument(self):
        for args in ((1, 2), ((), ()), ((1,), 2, 3)):
            with self.assertRaises(TypeError):
                tuple(*args)


if __name__ == "__main__":
    unittest.main()
