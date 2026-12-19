"""`list(g)` of `groupby` groups taken whole: groups that reach the
source's end, groups left partly consumed, mixed key kinds, tuple and
string sources, stale groups, and the groupby's state after each."""

import itertools
import unittest

N = 300


class ListOfGroupTest(unittest.TestCase):
    def test_counts(self):
        data = [1, 1, 2, 2, 2, 3]
        for _ in range(N):
            self.assertEqual([(k, len(list(g))) for k, g in itertools.groupby(data)],
                             [(1, 2), (2, 3), (3, 1)])
            self.assertEqual([list(g) for _, g in itertools.groupby(("a", "a", "b"))],
                             [["a", "a"], ["b"]])
            self.assertEqual([list(g) for _, g in itertools.groupby([])], [])

    def test_source_end_then_stop(self):
        for _ in range(N):
            gb = itertools.groupby([5, 5])
            k, g = next(gb)
            self.assertEqual(list(g), [5, 5])
            self.assertEqual(list(g), [])
            with self.assertRaises(StopIteration):
                next(gb)

    def test_partly_consumed_and_stale(self):
        for _ in range(N):
            gb = itertools.groupby([1, 1, 1, 2, 2])
            _, g1 = next(gb)
            self.assertEqual(next(g1), 1)
            self.assertEqual(list(g1), [1, 1])
            _, g2 = next(gb)
            self.assertEqual(list(g1), [])
            self.assertEqual(list(g2), [2, 2])
            gb = itertools.groupby("aabbc")
            _, ga = next(gb)
            _, gbb = next(gb)
            self.assertEqual(list(ga), [])
            self.assertEqual(list(gbb), ["b", "b"])
            self.assertEqual([k for k, _ in gb], ["c"])

    def test_mixed_and_heap_items(self):
        class E:
            def __init__(self, v):
                self.v = v

            def __eq__(self, o):
                return isinstance(o, E) and self.v == o.v

            __hash__ = None

        for _ in range(N):
            self.assertEqual([list(g) for _, g in itertools.groupby([1, 1, "1", "1", 1.0, 1])],
                             [[1, 1], ["1", "1"], [1.0, 1]])
            got = [len(list(g)) for _, g in itertools.groupby([E(1), E(1), E(2)])]
            self.assertEqual(got, [2, 1])
            self.assertEqual([list(g) for _, g in itertools.groupby([True, 1, 1, 2])],
                             [[True, 1, 1], [2]])
            big = 2**70
            self.assertEqual([len(list(g)) for _, g in itertools.groupby([big, big, 3])], [2, 1])

    def test_shared_source_list(self):
        data = ["x", "x", "y"]
        for _ in range(N):
            it = iter(data)
            gb = itertools.groupby(it)
            self.assertEqual([list(g) for _, g in gb], [["x", "x"], ["y"]])
            self.assertEqual(list(it), [])
            data.append("y")
            self.assertEqual([list(g) for _, g in itertools.groupby(data)][-1][-2:], ["y", "y"])
            data.pop()


if __name__ == "__main__":
    unittest.main()
