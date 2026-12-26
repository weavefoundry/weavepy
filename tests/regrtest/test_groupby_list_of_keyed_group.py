"""`list(g)` of `groupby` groups whose key reads one part of each item
(`itemgetter`, `attrgetter`, a lambda that indexes its argument): whole
groups, groups left partly consumed, stale groups, keys that fail or
compare by running code, sources that end, and the groupby's state after
each."""

import itertools
import unittest
from operator import attrgetter, itemgetter

N = 600

PAIRS = [("a", 1), ("a", 2), ("b", 3), ("b", 4), ("b", 5), ("c", 6)]
GROUPED = [("a", [("a", 1), ("a", 2)]),
           ("b", [("b", 3), ("b", 4), ("b", 5)]),
           ("c", [("c", 6)])]


class Rec:
    def __init__(self, k, v):
        self.k = k
        self.v = v

    def __repr__(self):
        return "Rec(%r, %r)" % (self.k, self.v)


class Loud:
    """A key that compares by running code."""
    calls = 0

    def __init__(self, k):
        self.k = k

    def __eq__(self, other):
        Loud.calls += 1
        return isinstance(other, Loud) and self.k == other.k

    __hash__ = None


class ListOfKeyedGroupTest(unittest.TestCase):
    def test_itemgetter_and_lambda(self):
        ig = itemgetter(0)
        for _ in range(N):
            self.assertEqual([(k, list(g)) for k, g in itertools.groupby(PAIRS, key=ig)],
                             GROUPED)
            self.assertEqual([(k, list(g)) for k, g in
                              itertools.groupby(tuple(PAIRS), lambda t: t[0])], GROUPED)
            self.assertEqual([(k, len(list(g))) for k, g in
                              itertools.groupby([[1, 0], [1, 1], [2, 0]], key=itemgetter(0))],
                             [(1, 2), (2, 1)])
            self.assertEqual([list(g) for _, g in itertools.groupby([], key=ig)], [])

    def test_attrgetter_and_dict_key(self):
        recs = [Rec(1, "x"), Rec(1, "y"), Rec(2, "z")]
        dicts = [{"k": 1}, {"k": 1}, {"k": 3}]
        for _ in range(N):
            self.assertEqual([[r.v for r in g] for _, g in
                              itertools.groupby(recs, key=attrgetter("k"))],
                             [["x", "y"], ["z"]])
            self.assertEqual([(k, list(g)) for k, g in
                              itertools.groupby(recs, key=attrgetter("k"))][0][1],
                             recs[:2])
            self.assertEqual([(k, len(list(g))) for k, g in
                              itertools.groupby(dicts, key=itemgetter("k"))],
                             [(1, 2), (3, 1)])

    def test_partly_consumed_and_stale(self):
        ig = itemgetter(0)
        for _ in range(N):
            gb = itertools.groupby(PAIRS, key=ig)
            k, ga = next(gb)
            self.assertEqual(next(ga), ("a", 1))
            self.assertEqual(list(ga), [("a", 2)])
            self.assertEqual(list(ga), [])
            k, gb_ = next(gb)
            self.assertEqual(k, "b")
            self.assertEqual(list(ga), [])
            k, gc = next(gb)
            self.assertEqual(k, "c")
            self.assertEqual(list(gb_), [])
            self.assertEqual(list(gc), [("c", 6)])
            with self.assertRaises(StopIteration):
                next(gb)
            # A group drained whole leaves the next group's first item
            # current.
            gb = itertools.groupby(PAIRS, key=ig)
            _, ga = next(gb)
            self.assertEqual(list(ga), [("a", 1), ("a", 2)])
            k, g = next(gb)
            self.assertEqual((k, next(g)), ("b", ("b", 3)))

    def test_key_that_fails(self):
        data = [(1, "a"), (1, "b"), (), (2, "c")]
        for _ in range(N):
            gb = itertools.groupby(data, key=itemgetter(0))
            k, g = next(gb)
            self.assertEqual(k, 1)
            with self.assertRaises(IndexError):
                list(g)
            self.assertEqual([(k, list(g)) for k, g in gb], [(2, [(2, "c")])])

    def test_keys_that_compare_by_running_code(self):
        data = [(Loud(1), 1), (Loud(1), 2), (Loud(2), 3)]
        for _ in range(N // 6):
            Loud.calls = 0
            out = [[v for _, v in g] for _, g in itertools.groupby(data, key=itemgetter(0))]
            self.assertEqual(out, [[1, 2], [3]])
            self.assertGreater(Loud.calls, 0)
            mixed = [(1, "a"), ("1", "b"), (1.0, "c"), (1, "d")]
            self.assertEqual([[v for _, v in g] for _, g in
                              itertools.groupby(mixed, key=itemgetter(0))],
                             [["a"], ["b"], ["c", "d"]])

    def test_source_held_only_by_groupby(self):
        dead = []

        class D:
            def __init__(self, k):
                self.k = k

            def __del__(self):
                dead.append(self.k)

        for _ in range(N // 6):
            dead.clear()
            gb = itertools.groupby([D(1), D(1), D(2)], key=attrgetter("k"))
            sizes = [(k, len(list(g))) for k, g in gb]
            self.assertEqual(sizes, [(1, 2), (2, 1)])
            del gb
            self.assertEqual(sorted(dead), [1, 1, 2])

    def test_list_source_changes_between_groups(self):
        for _ in range(N):
            data = [(0, "a"), (0, "b"), (1, "c")]
            gb = itertools.groupby(data, key=itemgetter(0))
            _, g = next(gb)
            data.append((1, "d"))
            self.assertEqual(list(g), [(0, "a"), (0, "b")])
            k, g = next(gb)
            self.assertEqual((k, list(g)), (1, [(1, "c"), (1, "d")]))


if __name__ == "__main__":
    unittest.main()
