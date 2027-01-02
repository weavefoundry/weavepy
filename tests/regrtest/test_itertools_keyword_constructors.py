"""itertools constructors given parameters by keyword in warm loops
(combinations(xs, r=2), accumulate(xs, func=f), count(step=2),
repeat(x, times=3), permutations(xs, r=...)), ranges as product pools,
and the errors CPython raises for parameters given twice, missing or of
the wrong kind."""

import itertools
import operator
import unittest

N = 400


class KeywordConstructorTest(unittest.TestCase):
    def test_combinations_and_permutations(self):
        xs = [3, 1, 2]
        for _ in range(N):
            self.assertEqual(list(itertools.combinations(xs, r=2)), [(3, 1), (3, 2), (1, 2)])
            self.assertEqual(list(itertools.combinations(xs, r=0)), [()])
            self.assertEqual(list(itertools.combinations(xs, r=5)), [])
            self.assertEqual(
                list(itertools.combinations_with_replacement("ab", r=2)),
                [("a", "a"), ("a", "b"), ("b", "b")],
            )
            self.assertEqual(len(list(itertools.permutations(xs, r=2))), 6)
            self.assertEqual(len(list(itertools.permutations(xs, r=None))), 6)
            self.assertEqual(list(itertools.combinations(iterable=xs, r=1)), [(3,), (1,), (2,)])

    def test_accumulate(self):
        xs = [1, 2, 3, 4]
        for _ in range(N):
            self.assertEqual(list(itertools.accumulate(xs, func=operator.mul)), [1, 2, 6, 24])
            self.assertEqual(list(itertools.accumulate(xs, func=None)), [1, 3, 6, 10])
            self.assertEqual(
                list(itertools.accumulate(xs, func=operator.mul, initial=2)), [2, 2, 4, 12, 48]
            )
            self.assertEqual(list(itertools.accumulate([], func=max, initial=5)), [5])
            self.assertEqual(list(itertools.accumulate(xs, max)), [1, 2, 3, 4])

    def test_count_and_repeat(self):
        for _ in range(N):
            self.assertEqual(list(itertools.islice(itertools.count(step=2), 3)), [0, 2, 4])
            self.assertEqual(list(itertools.islice(itertools.count(start=5), 2)), [5, 6])
            self.assertEqual(
                list(itertools.islice(itertools.count(start=1.5, step=0.5), 3)), [1.5, 2.0, 2.5]
            )
            self.assertEqual(list(itertools.repeat("x", times=3)), ["x", "x", "x"])
            self.assertEqual(list(itertools.repeat("x", times=-1)), [])
            self.assertEqual(repr(itertools.count(step=3)), "count(0, 3)")

    def test_product_of_ranges(self):
        for _ in range(N):
            self.assertEqual(len(list(itertools.product(range(4), repeat=2))), 16)
            self.assertEqual(list(itertools.product(range(2), range(1, 3))), [(0, 1), (0, 2), (1, 1), (1, 2)])
            self.assertEqual(list(itertools.product(range(3), repeat=0)), [()])
            self.assertEqual(list(itertools.product(range(0), range(3))), [])
            self.assertEqual(list(itertools.product(range(5, 0, -2))), [(5,), (3,), (1,)])

    def test_errors(self):
        xs = [1, 2]
        for _ in range(N // 4):
            with self.assertRaises(TypeError):
                itertools.combinations(xs, 2, r=2)
            with self.assertRaises(TypeError):
                itertools.combinations(xs)
            with self.assertRaises(ValueError):
                itertools.combinations(xs, r=-1)
            with self.assertRaises(TypeError):
                itertools.combinations(xs, r="2")
            with self.assertRaises(TypeError):
                itertools.accumulate(xs, operator.add, func=operator.mul)
            with self.assertRaises(TypeError):
                itertools.repeat("x", 2, times=3)
            with self.assertRaises(TypeError):
                itertools.count(1, start=2)
            with self.assertRaises(TypeError):
                itertools.combinations(xs, r=2, bogus=1)
            with self.assertRaises(ValueError):
                itertools.product(range(2), repeat=-1)

    def test_subclass(self):
        class C(itertools.combinations):
            pass

        for _ in range(N // 4):
            c = C([1, 2, 3], r=2)
            self.assertIs(type(c), C)
            self.assertEqual(list(c), [(1, 2), (1, 3), (2, 3)])


if __name__ == "__main__":
    unittest.main()
