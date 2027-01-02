"""list(itertools.product(a, b)) collected whole, from the start and
after partial consumption, and the iterator's state afterward."""

import itertools
import unittest


class ProductPairs(unittest.TestCase):
    def test_whole(self):
        a, b = range(5), "xyz"
        self.assertEqual(list(itertools.product(a, b)), [(i, c) for i in a for c in b])

    def test_after_partial_steps(self):
        for taken in range(0, 13):
            it = itertools.product([1, 2, 3, 4], ["a", "b", "c"])
            head = [next(it) for _ in range(taken)]
            rest = list(it)
            self.assertEqual(head + rest, [(i, c) for i in [1, 2, 3, 4] for c in "abc"])
            self.assertEqual(list(it), [])
            with self.assertRaises(StopIteration):
                next(it)

    def test_empty_pools(self):
        self.assertEqual(list(itertools.product([], [1])), [])
        self.assertEqual(list(itertools.product([1], [])), [])
        it = itertools.product([1], [])
        self.assertEqual(list(it), [])
        self.assertEqual(list(it), [])

    def test_repeat_two(self):
        self.assertEqual(list(itertools.product("ab", repeat=2)),
                         [("a", "a"), ("a", "b"), ("b", "a"), ("b", "b")])

    def test_three_pools(self):
        got = list(itertools.product([0, 1], [0, 1], [0, 1]))
        self.assertEqual(len(got), 8)
        self.assertEqual(got[5], (1, 0, 1))

    def test_items_shared(self):
        rows = [[1], [2]]
        got = list(itertools.product(rows, rows))
        self.assertIs(got[1][1], rows[1])
        self.assertIs(got[2][0], rows[1])

    def test_many(self):
        a = list(range(300))
        got = list(itertools.product(a, a))
        self.assertEqual(len(got), 90000)
        self.assertEqual(got[-1], (299, 299))
        self.assertEqual(got[301], (1, 1))


if __name__ == "__main__":
    unittest.main()
