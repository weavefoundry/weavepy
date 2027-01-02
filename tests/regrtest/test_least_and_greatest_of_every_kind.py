"""min() and max() of every kind of value, container, and key."""

import array
import collections
import datetime
import decimal
import fractions
import unittest

ROUNDS = 300


class Number(int):
    pass


class Word(str):
    pass


class Row(list):
    pass


def both(xs):
    return min(xs), max(xs)


def both_of(a, b):
    return min(a, b), max(a, b)


def both_by(xs, key):
    return min(xs, key=key), max(xs, key=key)


def both_of_by(a, b, key):
    return min(a, b, key=key), max(a, b, key=key)


def both_or(xs, default):
    return min(xs, default=default), max(xs, default=default)


PAIRS = [
    (1, 2), (1.5, 2), (-2 ** 70, 3), ("a", "b"), (b"a", b"b"),
    ((1, 2), (1, 3)), ([1], [1, 0]), ({1}, {1, 2}),
    (datetime.date(2020, 1, 1), datetime.date(2020, 1, 2)),
    (datetime.timedelta(1), datetime.timedelta(2)),
    (decimal.Decimal("1.5"), 2), (fractions.Fraction(1, 3), 0.5),
    (Number(1), Number(2)), (Word("a"), "b"), (Row([1]), Row([2])),
    (array.array("i", [1]), array.array("i", [2])),
    (collections.deque([1]), collections.deque([2])),
]


class MinMaxTests(unittest.TestCase):
    def test_every_pair(self):
        for _ in range(ROUNDS):
            for low, high in PAIRS:
                for a, b in (low, high), (high, low):
                    for got in both_of(a, b), both([a, b]), both((a, b)):
                        self.assertIs(got[0], low)
                        self.assertIs(got[1], high)

    def test_the_first_of_equals(self):
        for _ in range(ROUNDS):
            for a, b in (1, 1.0), (1.0, 1), (True, 1), ((1,), (1.0,)):
                got = both_of(a, b)
                self.assertIs(got[0], a)
                self.assertIs(got[1], a)
                got = both([a, b])
                self.assertIs(got[0], a)
                self.assertIs(got[1], a)
                got = both_of_by(a, b, lambda x: 0)
                self.assertIs(got[0], a)
                self.assertIs(got[1], a)

    def test_every_container(self):
        xs = [3, 1, 2]
        boxes = [xs, tuple(xs), set(xs), dict.fromkeys(xs), bytes(xs),
                 dict.fromkeys(xs).keys(), collections.deque(xs),
                 array.array("b", xs), bytearray(xs), range(1, 4),
                 collections.Counter(xs), collections.OrderedDict.fromkeys(xs)]
        for _ in range(ROUNDS // 5):
            for box in boxes:
                self.assertEqual(both(box), (1, 3))
                self.assertEqual(both_by(box, lambda x: -x), (3, 1))
                self.assertEqual(both_by(box, None), (1, 3))
                self.assertEqual(both_or(box, 9), (1, 3))
            self.assertEqual(both("bca"), ("a", "c"))
            self.assertEqual(both("b\u00e9\U0001f600"), ("b", "\U0001f600"))
            self.assertEqual(both(Word("bca")), ("a", "c"))
            self.assertEqual(max(iter(xs)), 3)
            self.assertEqual(min(iter(xs)), 1)

    def test_defaults_and_errors(self):
        def default_with_two():
            return max(1, 2, default=3)

        for _ in range(ROUNDS):
            self.assertEqual(both_or([], None), (None, None))
            self.assertEqual(both_or({}, 5), (5, 5))
            self.assertEqual(both_or("", "x"), ("x", "x"))
            with self.assertRaisesRegex(ValueError, "argument is emp"):
                both([])
            with self.assertRaisesRegex(TypeError, "not supported between"):
                both([1, "a"])
            with self.assertRaisesRegex(TypeError, "not supported between"):
                both_of(1, None)
            with self.assertRaisesRegex(TypeError, "not iterable"):
                both(5)
            with self.assertRaisesRegex(TypeError, "default"):
                default_with_two()

    def test_nan_and_order(self):
        nan = float("nan")
        for _ in range(ROUNDS):
            self.assertIs(max([nan, 1.0]), nan)
            self.assertEqual(max([1.0, nan]), 1.0)
            self.assertIs(min([nan, 1.0]), nan)
            self.assertIs(max(nan, 1), nan)

    def test_a_class_that_orders_itself(self):
        class Backward(int):
            def __lt__(self, other):
                return int(self) > int(other)

            def __gt__(self, other):
                return int(self) < int(other)

        for _ in range(ROUNDS):
            a, b = Backward(1), Backward(2)
            self.assertEqual(both_of(a, b), (b, a))
            self.assertIs(both([a, b])[0], b)
            self.assertIs(both_of(a, 2)[0], 2)

    def test_keys_that_raise(self):
        def key(x):
            raise KeyError(x)

        for _ in range(ROUNDS):
            with self.assertRaises(KeyError):
                both_by([1, 2], key)
            with self.assertRaises(KeyError):
                both_of_by(1, 2, key)
            self.assertEqual(both_of_by("bb", "a", len), ("a", "bb"))
            self.assertEqual(both_of_by(10, 9, str), (10, 9))


if __name__ == "__main__":
    unittest.main()
