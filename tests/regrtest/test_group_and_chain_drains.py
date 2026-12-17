"""groupby groups, chains of fresh literals, bisect and heapq keys.

Compiled code may drain these in place before the caller's frame is
registered, and may apply a pure Python key without the full call; the
results, raises and side effects must match, in loops long enough for
every tier.
"""

import bisect
import heapq
import itertools
import operator
import unittest

N = 300
WORDS = "alpha beta gamma delta epsilon zeta eta theta".split()


class P:
    def __init__(self, x):
        self.x = x

    def __repr__(self):
        return f"P({self.x})"


OBJS = [P(i) for i in range(6)]


class GroupAndChain(unittest.TestCase):
    def test_groupby_groups(self):
        want = [(5, 1), (4, 1), (5, 2), (7, 1), (4, 1), (3, 1), (5, 1)]
        for _ in range(N):
            self.assertEqual(
                [(k, len(list(g))) for k, g in itertools.groupby(WORDS,
                                                                 key=len)],
                want)
            self.assertEqual(
                [list(g) for _, g in itertools.groupby([1, 1, 2, 3, 3])],
                [[1, 1], [2], [3, 3]])
            self.assertEqual(
                [list(g) for _, g in itertools.groupby(
                    [(1, "a"), (1, "b"), (2, "c")], key=lambda t: t[0])],
                [[(1, "a"), (1, "b")], [(2, "c")]])

    def test_groupby_skipped_and_raising_groups(self):
        for _ in range(N):
            groups = itertools.groupby("aabbbc")
            k1, g1 = next(groups)
            k2, g2 = next(groups)
            self.assertEqual(list(g1), [])
            self.assertEqual(list(g2), ["b", "b", "b"])
            with self.assertRaises(TypeError):
                [list(g) for _, g in itertools.groupby([1, "x"], key=abs)]

    def test_chains_of_fresh_literals(self):
        for _ in range(N):
            self.assertEqual(
                list(itertools.chain.from_iterable([[1, 2], [3], [4, 5]])),
                [1, 2, 3, 4, 5])
            self.assertEqual(list(itertools.chain([1, 2], (3, 4))),
                             [1, 2, 3, 4])
            self.assertEqual(
                list(itertools.chain.from_iterable(([1, [2]], ["x"]))),
                [1, [2], "x"])
            self.assertEqual(list(itertools.chain([], [], [1])), [1])

    def test_bisect_with_python_keys(self):
        for _ in range(N):
            self.assertEqual(bisect.bisect_left(OBJS, 2, key=lambda p: p.x),
                             2)
            self.assertEqual(bisect.bisect_right(OBJS, 2,
                                                 key=operator.attrgetter("x")),
                             3)
            xs = [P(1), P(3)]
            bisect.insort(xs, P(2), key=lambda p: p.x)
            self.assertEqual([p.x for p in xs], [1, 2, 3])
            with self.assertRaises(AttributeError):
                bisect.bisect_left([1, 2], 1, key=lambda p: p.x)
            calls = []

            def key(p):
                calls.append(p.x)
                return p.x
            self.assertEqual(bisect.bisect_left(OBJS, 4, key=key), 4)
            self.assertTrue(calls)

    def test_heapq_with_keys(self):
        for _ in range(N):
            self.assertEqual(
                [p.x for p in heapq.nlargest(2, OBJS, key=lambda p: p.x)],
                [5, 4])
            self.assertEqual(
                [p.x for p in heapq.nsmallest(2, OBJS, key=lambda p: -p.x)],
                [5, 4])
            ties = [P(1), P(1), P(0)]
            self.assertEqual(heapq.nlargest(2, ties, key=lambda p: p.x),
                             ties[:2])

    def test_sort_of_records_with_unique_columns(self):
        a, b, c = P(1), P(2), P(3)
        for _ in range(N):
            recs = [(2, 0, a), (2, -1, b), (1, -2, c)]
            recs.sort(reverse=True)
            self.assertEqual(recs, [(2, 0, a), (2, -1, b), (1, -2, c)])
            self.assertEqual(sorted([("b", a), ("a", b)]),
                             [("a", b), ("b", a)])
            with self.assertRaises(TypeError):
                sorted([(1, a), (1, b)])
            with self.assertRaises(TypeError):
                sorted([(1, 0, a), ("x", 1, b)])


if __name__ == "__main__":
    unittest.main()
