"""list(combinations(pool, r)) collected whole, from a fresh iterator and
from one partly consumed, matching a step-by-step walk; and defaultdict's
default_factory set at construction, read and replaced."""

import collections
import itertools
import unittest


def reference(pool, r):
    pool = list(pool)
    n = len(pool)
    out = []

    def walk(start, picked):
        if len(picked) == r:
            out.append(tuple(pool[i] for i in picked))
            return
        for i in range(start, n):
            walk(i + 1, picked + [i])

    if r <= n:
        walk(0, [])
    return out


class CombinationsCollectTest(unittest.TestCase):
    def test_whole(self):
        for _ in range(200):
            for n in range(7):
                for r in range(8):
                    self.assertEqual(
                        list(itertools.combinations(range(n), r)),
                        reference(range(n), r),
                    )

    def test_partly_consumed(self):
        for _ in range(500):
            it = itertools.combinations("abcde", 3)
            first = [next(it), next(it)]
            rest = list(it)
            self.assertEqual(first + rest, reference("abcde", 3))
            self.assertEqual(list(it), [])
            self.assertEqual(next(it, None), None)

    def test_tuple_and_sorted(self):
        for _ in range(500):
            self.assertEqual(
                tuple(itertools.combinations([3, 1, 2], 2)),
                ((3, 1), (3, 2), (1, 2)),
            )
            self.assertEqual(len(list(itertools.combinations(range(30), 3))), 4060)

    def test_items_are_shared(self):
        a, b = [1], [2]
        for _ in range(500):
            pairs = list(itertools.combinations([a, b], 2))
            self.assertIs(pairs[0][0], a)
            self.assertIs(pairs[0][1], b)

    def test_empty_cases(self):
        for _ in range(500):
            self.assertEqual(list(itertools.combinations([], 0)), [()])
            self.assertEqual(list(itertools.combinations("ab", 0)), [()])
            self.assertEqual(list(itertools.combinations("ab", 3)), [])


class DefaultFactorySlotTest(unittest.TestCase):
    def test_factory_round_trip(self):
        for i in range(2000):
            d = collections.defaultdict(list)
            d["k"].append(i)
            self.assertIs(d.default_factory, list)
            self.assertEqual(d, {"k": [i]})
            d.default_factory = set
            d["s"].add(i)
            self.assertEqual(d["s"], {i})
            d.default_factory = None
            with self.assertRaises(KeyError):
                d["missing"]
            self.assertIsNone(collections.defaultdict().default_factory)

    def test_copy_keeps_factory(self):
        for _ in range(500):
            d = collections.defaultdict(int, a=1)
            c = d.copy()
            self.assertIs(c.default_factory, int)
            c["b"] += 2
            self.assertEqual(c, {"a": 1, "b": 2})
            self.assertEqual(repr(c), "defaultdict(<class 'int'>, {'a': 1, 'b': 2})")


if __name__ == "__main__":
    unittest.main()
