"""Items of a tuple or list read by an int inside small functions and
lambdas used as sort keys and callbacks (`kv[1]`, `row[-1]`): values,
negative and out-of-range indexes, items of containers the function made
itself, in loops long enough for every tier."""

import unittest

N = 8000


class LeafTupleAndListItems(unittest.TestCase):
    def test_sort_keys(self):
        d = {"a": 3, "b": 1, "c": 2}
        rows = [[3, "c"], [1, "a"], [2, "b"]]
        for _ in range(N):
            self.assertEqual(
                sorted(d.items(), key=lambda kv: -kv[1]),
                [("a", 3), ("c", 2), ("b", 1)],
            )
            self.assertEqual(sorted(rows, key=lambda r: r[-1])[0], [1, "a"])
            self.assertEqual(max(d.items(), key=lambda kv: kv[1] * 2), ("a", 3))

    def test_out_of_range_raises(self):
        pairs = [(1, 2), (3,)]
        for _ in range(N):
            with self.assertRaisesRegex(IndexError, "tuple index out of range"):
                sorted(pairs, key=lambda p: p[1])
            with self.assertRaisesRegex(IndexError, "list index out of range"):
                list(map(lambda r: r[5], [[1]]))

    def test_items_of_made_containers(self):
        def first(s):
            return s.split(".")[0]

        def pair(x):
            return (x, x + 1)[1]

        for _ in range(N):
            self.assertEqual(list(map(first, ["a.b", "c.d"])), ["a", "c"])
            self.assertEqual(sum(map(pair, [1, 2])), 5)

    def test_heap_items(self):
        objs = [object(), object()]
        rows = [(1, objs[0]), (0, objs[1])]
        for _ in range(N):
            got = [r[1] for r in sorted(rows, key=lambda r: r[0])]
            self.assertIs(got[0], objs[1])
            self.assertEqual(list(map(lambda r: r[-1], rows)), [objs[0], objs[1]])


if __name__ == "__main__":
    unittest.main()
