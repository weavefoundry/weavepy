"""`for a, b in pairwise(xs)` loops whose pairs go straight to the targets.

Each step of a `pairwise` over a list's, tuple's, or other plain cursor
gives the previous item and the new one with no tuple built, its first
step included. Each case runs hot with heap items and must agree with
CPython: short sources, a list that grows during the loop, a loop broken
and resumed, kept pairs, other sources, and reference counts.
"""

import sys
import unittest
from itertools import pairwise

N = 400


class Item:
    def __init__(self, k):
        self.k = k


class PairwiseFusedPairTests(unittest.TestCase):
    def test_list_of_strings(self):
        words = ["w%d" % i for i in range(6)]

        def run():
            out = None
            for _ in range(N):
                out = []
                for a, b in pairwise(words):
                    out.append(a + b)
            return out

        self.assertEqual(run(), ["w0w1", "w1w2", "w2w3", "w3w4", "w4w5"])

    def test_short_sources(self):
        def run(xs):
            out = None
            for _ in range(N):
                out = [(a, b) for a, b in pairwise(xs)]
            return out

        self.assertEqual(run([]), [])
        self.assertEqual(run(["a"]), [])
        self.assertEqual(run(["a", "b"]), [("a", "b")])
        self.assertEqual(run(("a", "b", "c")), [("a", "b"), ("b", "c")])

    def test_other_sources(self):
        def run(make):
            out = None
            for _ in range(N):
                out = [a * 10 + b for a, b in pairwise(make())]
            return out

        self.assertEqual(run(lambda: range(5)), [1, 12, 23, 34])
        self.assertEqual(run(lambda: (i for i in range(5))), [1, 12, 23, 34])
        self.assertEqual(run(lambda: iter([0, 1, 2, 3, 4])), [1, 12, 23, 34])
        out = None
        for _ in range(N):
            out = ["".join(p) for p in pairwise("abcd")]
        self.assertEqual(out, ["ab", "bc", "cd"])

    def test_list_grows(self):
        def run():
            out = None
            for _ in range(N):
                xs = ["x0", "x1"]
                out = []
                for a, b in pairwise(xs):
                    if len(xs) < 5:
                        xs.append("x%d" % len(xs))
                    out.append(b)
            return out

        self.assertEqual(run(), ["x1", "x2", "x3", "x4"])

    def test_break_and_resume(self):
        xs = [Item(i) for i in range(8)]

        def run():
            out = None
            for _ in range(N):
                p = pairwise(xs)
                out = []
                for a, b in p:
                    out.append(a.k)
                    if b.k == 3:
                        break
                for a, b in p:
                    out.append(b.k)
            return out

        self.assertEqual(run(), [0, 1, 2, 4, 5, 6, 7])

    def test_kept_pairs(self):
        xs = [[i] for i in range(5)]

        def run():
            kept = None
            for _ in range(N):
                kept = []
                for pair in pairwise(xs):
                    kept.append(pair)
            return kept

        kept = run()
        self.assertEqual(kept, [(xs[i], xs[i + 1]) for i in range(4)])
        self.assertTrue(all(type(p) is tuple for p in kept))

    def test_nested_pairwise(self):
        def run():
            out = None
            for _ in range(N):
                out = [(a, b) for a, b in pairwise(pairwise("abcd"))]
            return out

        self.assertEqual(
            run(),
            [(("a", "b"), ("b", "c")), (("b", "c"), ("c", "d"))],
        )

    def test_refcounts(self):
        objs = [Item(i) for i in range(6)]
        before = [sys.getrefcount(o) for o in objs]

        def run():
            total = 0
            for _ in range(N):
                for a, b in pairwise(objs):
                    total += b.k - a.k
            return total

        self.assertEqual(run(), N * 5)
        self.assertEqual([sys.getrefcount(o) for o in objs], before)

    def test_exhausted_stays_exhausted(self):
        def run():
            out = None
            for _ in range(N):
                xs = ["a", "b", "c"]
                p = pairwise(xs)
                out = [b for a, b in p]
                xs.append("d")
                out += [b for a, b in p]
            return out

        self.assertEqual(run(), ["b", "c"])


if __name__ == "__main__":
    unittest.main()
