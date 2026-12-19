"""Sorting tuples of ints, bools and strings (the items themselves or keys
from `itemgetter(1, 0)`), whose elements compare natively, keeps CPython's
order and errors: ties broken by later fields, shorter tuples first, bools
as ints, strings in code-point order, stability, reverse, and a string
against an int raising `TypeError`."""

import operator
import random
import unittest

N = 300


class SortTupleKeysTests(unittest.TestCase):
    def test_against_reference(self):
        r = random.Random(3)
        words = ["b", "a", "ab", "", "\xe9", "z", "\U0001f600", "Z", "aa"]
        for _ in range(N):
            items = [(r.choice(words), r.randrange(-3, 4), r.choice((True, False, 0, 1)))
                     for _ in range(r.randrange(0, 12))]
            key = operator.itemgetter(1, 0)
            got = sorted(items, key=key)
            want = sorted(items, key=lambda t: (t[1], t[0]))
            self.assertEqual(got, want)
            self.assertEqual(sorted(items), sorted(items, key=lambda t: t))
            self.assertEqual(sorted(items, reverse=True), sorted(items, key=lambda t: t, reverse=True))
            self.assertEqual(sorted(items, key=operator.itemgetter(2, 1, 0)),
                             sorted(items, key=lambda t: (t[2], t[1], t[0])))

    def test_order_details(self):
        for _ in range(N):
            self.assertEqual(sorted([(1, "b"), (1,), (0, "z"), (1, "a")]),
                             [(0, "z"), (1,), (1, "a"), (1, "b")])
            self.assertEqual(sorted([("\U0001f600",), ("￿",), ("\xe9",), ("e",)]),
                             [("e",), ("\xe9",), ("￿",), ("\U0001f600",)])
            self.assertEqual(sorted([(True, 2), (0, 1), (1, 1), (False, 0)]),
                             [(False, 0), (0, 1), (1, 1), (True, 2)])
            pairs = [("x", 1), ("y", 1), ("z", 0)]
            self.assertEqual(sorted(pairs, key=operator.itemgetter(1, 1)),
                             [("z", 0), ("x", 1), ("y", 1)])

    def test_mixed_raises(self):
        with self.assertRaises(TypeError):
            sorted([(1, "a"), ("a", 1)])
        with self.assertRaises(TypeError):
            sorted([(1, "a"), (1, 2)])
        self.assertEqual(sorted([(1, "a"), (2, 2)]), [(1, "a"), (2, 2)])


if __name__ == "__main__":
    unittest.main()
