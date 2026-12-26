"""Operators, iteration, and hashing of classes that wrap or extend built-in
types, as template and header libraries write them: run often enough that
compiled code takes them, with the answers CPython gives."""

import collections

import datetime
import decimal
import sys
import unittest
from collections.abc import MutableMapping

ROUNDS = 400


class Mark(str):
    log = []

    def __add__(self, other):
        if isinstance(other, str):
            return self.__class__(super().__add__(other))
        self.log.append(other)
        return NotImplemented

    def __radd__(self, other):
        if isinstance(other, str):
            return self.__class__(str(other) + str(self))
        return NotImplemented

    def __mul__(self, n):
        if n == 1:
            return self
        return NotImplemented

    def __mod__(self, arg):
        return self.__class__(super().__mod__(arg))


class Tens(int):
    def __add__(self, other):
        if other == 1:
            return NotImplemented
        return Tens(int(self) + int(other) * 10)


class Row(list):
    def __add__(self, other):
        if isinstance(other, Row):
            return NotImplemented
        return Row(list(self) + list(other))


class Never(str):
    def __mod__(self, arg):
        return NotImplemented


class Joined(set):
    def __or__(self, other):
        return NotImplemented


class Loud(str):
    def __add__(self, other):
        raise KeyError(other)


class Operators(unittest.TestCase):
    def test_a_str_subclass_adds(self):
        mark = Mark("<b>")
        for i in range(ROUNDS):
            out = mark + "x"
            self.assertIs(type(out), Mark)
            self.assertEqual(out, "<b>x")
            out = "x" + mark
            self.assertIs(type(out), Mark)
            self.assertEqual(out, "x<b>")
            out = mark
            out += "y"
            self.assertIs(type(out), Mark)
            self.assertEqual(mark % (), "<b>")
            self.assertEqual(Mark("%s-%s") % (i, "a"), "%d-a" % i)

    def test_a_declined_operator_goes_on(self):
        mark, row = Mark("ab"), Row([1])
        for _ in range(ROUNDS):
            self.assertIs(mark * 1, mark)
            # (The method stands in for the base's operator for good.)
            with self.assertRaises(TypeError):
                mark * 3
            with self.assertRaises(TypeError):
                row + Row([2])
            self.assertIs(type(row + [2]), Row)
            # (The other operand's type still has its say.)
            self.assertEqual(Tens(5) + 1, 6)
            self.assertEqual(Tens(5) + 2, 25)
            self.assertEqual(Never("%s") % "a", "a")
            with self.assertRaises(TypeError):
                Never("%s") % 5
            with self.assertRaises(TypeError):
                Never("%s") % ("a",)
            self.assertEqual(Joined({1}) | {2}, {1, 2})
            with self.assertRaises(TypeError):
                Joined({1}) | 5

    def test_a_declined_operator_raises_once(self):
        mark = Mark("ab")
        del Mark.log[:]
        for _ in range(ROUNDS):
            with self.assertRaises(TypeError):
                mark + 5
            out = mark
            with self.assertRaises(TypeError):
                out += 5
        self.assertEqual(len(Mark.log), 2 * ROUNDS)

    def test_an_error_passes_through(self):
        loud = Loud("a")
        for i in range(ROUNDS):
            with self.assertRaises(KeyError) as caught:
                loud + str(i)
            self.assertEqual(caught.exception.args, (str(i),))


class Held(MutableMapping):
    def __init__(self, data=()):
        self.data = dict(data)

    def __getitem__(self, key):
        return self.data[key]

    def __setitem__(self, key, value):
        self.data[key] = value

    def __delitem__(self, key):
        del self.data[key]

    def __iter__(self):
        return iter(self.data)

    def __len__(self):
        return len(self.data)


class Members:
    def __init__(self, items):
        self.items = items

    def __iter__(self):
        return iter(self.items)


class Iteration(unittest.TestCase):
    def test_a_mapping_over_a_dictionary(self):
        held = Held({"a": 1, "b": 2})
        for i in range(ROUNDS):
            self.assertEqual([k for k in held], ["a", "b"])
            got = []
            for key, value in held.items():
                got.append((key, value))
            self.assertEqual(got, [("a", 1), ("b", 2)])
            self.assertEqual(dict(held), {"a": 1, "b": 2})
            self.assertEqual(list(held.values()), [1, 2])

    def test_a_dictionary_that_changes_under_its_loop(self):
        for i in range(ROUNDS):
            held = Held({"a": 1, "b": 2})
            with self.assertRaises(RuntimeError):
                for key in held:
                    held["c%d" % i] = 1

    def test_a_set_and_what_isnt_a_container(self):
        members, wrong = Members({3}), Members(5)
        for _ in range(ROUNDS):
            for item in members:
                self.assertEqual(item, 3)
            with self.assertRaises(TypeError):
                for item in wrong:
                    pass
        members.items = [4, 5]
        self.assertEqual([x for x in members], [4, 5])
        members.items = iter([6])
        self.assertEqual([x for x in members], [6])
        members.items = "ab"
        self.assertEqual([x for x in members], ["a", "b"])


class Slotted:
    __slots__ = ("a", "b", "__weakref__")

    def __init__(self, a, b):
        self.a = a
        self.b = b

    def __eq__(self, other):
        return type(self) is type(other) and self.a == other.a

    def __hash__(self):
        return hash((type(self), self.a))


class Other(Slotted):
    __slots__ = ()


class Hashing(unittest.TestCase):
    def test_a_key_hashed_with_its_class(self):
        table = {Slotted(i, 0): i for i in range(8)}
        for i in range(ROUNDS):
            self.assertEqual(table[Slotted(i % 8, 1)], i % 8)
            self.assertNotIn(Other(i % 8, 1), table)
            self.assertNotIn(Slotted(9, 1), table)
        self.assertEqual(hash(Slotted(1, 0)), hash((Slotted, 1)))
        self.assertEqual(hash((int, 1)), hash((int, 1)))
        self.assertNotEqual(hash((int, 1)), hash((str, 1)))

    def test_classes_whose_metaclass_hashes(self):
        class Named(type):
            def __hash__(cls):
                return hash(cls.__name__)

            def __eq__(cls, other):
                return cls.__name__ == other.__name__

        class Never(type):
            __hash__ = None

        first, second = Named("A", (), {}), Named("A", (), {})
        never = Never("B", (), {})
        table = {(first, 1): "found"}
        for _ in range(ROUNDS):
            self.assertEqual(table[second, 1], "found")
            self.assertEqual(hash((first, 1)), hash((second, 1)))
            for use in (
                lambda: hash(never),
                lambda: hash((never, 1)),
                lambda: {never: 1},
                lambda: {(never, 2): 1},
                lambda: table.get((never, 1)),
            ):
                with self.assertRaises(TypeError):
                    use()

    def test_classes_whose_metaclass_keeps_the_identity_hash(self):
        class Tagged(type):
            def __eq__(cls, other):
                return cls is other or getattr(other, "tag", None) == "same"

            __hash__ = type.__hash__

        class Object(Tagged):
            __hash__ = object.__hash__

        for meta in (Tagged, Object):
            one, two = meta("One", (), {}), meta("Two", (), {})
            table, names = {one: 1, (one, 1): 2}, {one}
            for _ in range(ROUNDS):
                self.assertEqual(hash(one), type.__hash__(one))
                self.assertEqual((table[one], table[one, 1]), (1, 2))
                self.assertIn(one, names)
                self.assertNotIn(two, names)
                self.assertIsNone(table.get(two))
                self.assertIsNone(table.get((two, 1)))


class Exact(unittest.TestCase):
    def test_decimal_powers(self):
        decimal_ = decimal.Decimal
        expect = {
            ("10", -2): "0.01",
            ("10", 0): "1",
            ("2", -3): "0.125",
            ("3", -1): "0.3333333333333333333333333333",
            ("-2", -3): "-0.125",
            ("1.10", 3): "1.331000",
            ("1.10", -1): "0.9090909090909090909090909091",
            ("0", 3): "0",
            ("-1", -7): "-1",
            ("0.5", -2): "4",
        }
        for _ in range(ROUNDS // 8):
            for (base, power), want in expect.items():
                self.assertEqual(str(decimal_(base) ** power), want)
            self.assertEqual(str(decimal_(0) ** -1), "Infinity")
            self.assertEqual(str(decimal_("-0") ** -3), "-Infinity")
            with self.assertRaises(decimal.InvalidOperation):
                decimal_(0) ** 0
        with decimal.localcontext() as ctx:
            ctx.prec = 5
            for _ in range(ROUNDS // 8):
                ctx.clear_flags()
                self.assertEqual(str(decimal_(3) ** -1), "0.33333")
                self.assertTrue(ctx.flags[decimal.Inexact])
                ctx.clear_flags()
                self.assertEqual(str(decimal_(10) ** -2), "0.01")
                self.assertFalse(ctx.flags[decimal.Inexact])

    def test_float_durations(self):
        delta = datetime.timedelta
        for _ in range(ROUNDS // 8):
            self.assertEqual(delta(seconds=0.5), delta(0, 0, 500000))
            self.assertEqual(delta(seconds=3700.0), delta(0, 3700))
            self.assertEqual(delta(days=-1.5), delta(-2, 43200))
            self.assertEqual(delta(microseconds=0.5), delta(0))
            self.assertEqual(delta(microseconds=1.5), delta(0, 0, 2))
            self.assertEqual(delta(microseconds=2.5), delta(0, 0, 2))
            self.assertEqual(delta(0, 1e-7, 0.4), delta(0, 0, 0))
            self.assertEqual(delta(0, 1e-7, 0.5), delta(0, 0, 1))
            self.assertEqual(delta(weeks=1.1, hours=2), delta(7, 67680))
            for wrong in (float("nan"), float("inf"), 1e30):
                with self.assertRaises((ValueError, OverflowError)):
                    delta(seconds=wrong)

    def test_byte_strings(self):
        allowed = b"abc\xff"
        full = frozenset("abcxyz")
        for _ in range(ROUNDS):
            self.assertTrue(97 in allowed)
            self.assertTrue(255 in allowed)
            self.assertFalse(100 in allowed)
            self.assertTrue(b"bc" in allowed)
            self.assertTrue(b"" in allowed)
            self.assertFalse(b"ca" in allowed)
            for wrong, error in ((256, ValueError), (-1, ValueError),
                                 ("a", TypeError), (1.0, TypeError)):
                with self.assertRaises(error):
                    wrong in allowed
            self.assertTrue(full.issuperset("axb"))
            self.assertFalse(full.issuperset("ab-"))
            self.assertTrue(full.issuperset(""))
            data = bytearray(b"ab")
            self.assertTrue(data == b"ab")
            self.assertTrue(b"ab" == data)
            self.assertTrue(data == bytearray(b"ab"))
            self.assertTrue(data < b"b")
            self.assertFalse(data != b"ab")
            self.assertFalse(data == "ab")


Cell = collections.namedtuple("Cell", "text width")


class Wide(Cell):
    __slots__ = ()

    @property
    def size(self):
        return self.width if self.text else 0


class Reads(unittest.TestCase):
    def test_a_property_of_a_named_tuple(self):
        cells = [Wide("a", 1), Wide("bc", 2), Wide("", 5)]
        for _ in range(ROUNDS):
            self.assertEqual(sum(c.size for c in cells), 3)
            self.assertEqual(max(c.size for c in cells), 2)

    def test_a_frame_shows_its_locals(self):
        def look(a, b):
            seen = sys._getframe().f_locals
            c = a + b
            self.assertEqual(seen["a"], a)
            self.assertEqual(seen["c"], c)
            self.assertIn("seen", seen)
            seen["b"] = 9
            self.assertEqual(b, 9)
            return dict(seen)

        for i in range(ROUNDS):
            got = look(i, 1)
            self.assertEqual((got["a"], got["b"], got["c"]), (i, 9, i + 1))
        here = [sys._getframe().f_locals for _ in range(1)][0]
        self.assertIn("i", here)

    def test_probes_that_find_nothing(self):
        class Holder:
            def method(self):
                pass

        holder = Holder()
        values = [holder.method, [].append, len, "a".join, 5, "a"]
        for _ in range(ROUNDS):
            for value in values:
                self.assertFalse(hasattr(value, "no_such_name"))
                self.assertIsNone(getattr(value, "no_such_name", None))
            self.assertTrue(hasattr([].append, "__self__"))
        Holder.method.no_such_name = 1
        self.assertTrue(hasattr(holder.method, "no_such_name"))
        self.assertFalse(hasattr([].append, "no_such_name"))


if __name__ == "__main__":
    unittest.main()
