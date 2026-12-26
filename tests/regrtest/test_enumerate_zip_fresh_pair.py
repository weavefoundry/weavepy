"""`enumerate(zip(xs, ys))` loops, whose zip pair is built fresh each step.

The loop's step gives the index and a new pair from the two sources'
cursors, which the unpacking after it takes apart in place. Each case
runs hot with heap items (strings built at run time, lists, instances)
and must agree with CPython: the items, kept pairs, strict and uneven
ends, a zip stepped by hand between loop steps, and reference counts
after the loop.
"""

import sys
import unittest

N = 400


class Item:
    def __init__(self, k):
        self.k = k


def make(n):
    words = ["w%d" % i for i in range(n)]
    lists = [[i] for i in range(n)]
    return words, lists


class EnumerateZipFreshPairTests(unittest.TestCase):
    def test_unpacked_items(self):
        words, lists = make(6)

        def run():
            out = None
            for _ in range(N):
                out = []
                for i, (w, l) in enumerate(zip(words, tuple(lists))):
                    out.append((i, w, l[0]))
            return out

        self.assertEqual(run(), [(i, "w%d" % i, i) for i in range(6)])

    def test_kept_pairs_are_distinct(self):
        words, lists = make(5)

        def run():
            kept = None
            for _ in range(N):
                kept = []
                for i, pair in enumerate(zip(words, lists), 10):
                    kept.append((i, pair))
            return kept

        kept = run()
        self.assertEqual([i for i, _ in kept], list(range(10, 15)))
        self.assertEqual([p for _, p in kept], list(zip(words, lists)))
        self.assertEqual(len({id(p) for _, p in kept}), 5)

    def test_pair_held_while_stepping(self):
        words, lists = make(4)

        def run():
            seen = None
            for _ in range(N):
                seen = []
                prev = None
                for i, (w, l) in enumerate(zip(words, lists)):
                    if prev is not None:
                        seen.append(prev)
                    prev = (w, l)
                seen.append(prev)
            return seen

        self.assertEqual(run(), list(zip(words, lists)))

    def test_uneven_end(self):
        words, lists = make(7)

        def run():
            out = None
            for _ in range(N):
                out = [(i, w) for i, (w, _) in enumerate(zip(words, lists[:3]))]
            return out

        self.assertEqual(run(), [(0, "w0"), (1, "w1"), (2, "w2")])

    def test_strict_end(self):
        words, lists = make(5)

        def run(ys):
            n = 0
            for _ in range(N):
                for i, (w, l) in enumerate(zip(words, ys, strict=True)):
                    n += i
            return n

        self.assertEqual(run(lists), N * 10)
        with self.assertRaises(ValueError):
            run(lists[:4])

    def test_same_iterator_twice(self):
        def run():
            out = None
            for _ in range(N):
                it = iter(["a", "b", "c", "d", "e"])
                out = [(i, x, y) for i, (x, y) in enumerate(zip(it, it))]
            return out

        self.assertEqual(run(), [(0, "a", "b"), (1, "c", "d")])

    def test_zip_stepped_by_hand(self):
        words, lists = make(9)

        def run():
            out = None
            for _ in range(N):
                z = zip(words, lists)
                out = []
                for i, (w, l) in enumerate(z):
                    out.append((i, w))
                    next(z, None)
            return out

        self.assertEqual(run(), [(0, "w0"), (1, "w2"), (2, "w4"), (3, "w6"), (4, "w8")])

    def test_list_grows_during_loop(self):
        def run():
            out = None
            for _ in range(N):
                xs = ["x0", "x1"]
                ys = ["y%d" % i for i in range(6)]
                out = []
                for i, (x, y) in enumerate(zip(xs, ys)):
                    if len(xs) < 4:
                        xs.append("x%d" % len(xs))
                    out.append(x + y)
            return out

        self.assertEqual(run(), ["x0y0", "x1y1", "x2y2", "x3y3"])

    def test_instances_and_refcounts(self):
        objs = [Item(i) for i in range(5)]
        names = ["n%d" % i for i in range(5)]
        before = [sys.getrefcount(o) for o in objs]

        def run():
            total = 0
            for _ in range(N):
                for i, (o, s) in enumerate(zip(objs, names)):
                    total += o.k + len(s) + i
            return total

        self.assertEqual(run(), N * (10 + 10 + 10))
        self.assertEqual([sys.getrefcount(o) for o in objs], before)

    def test_enumerate_kept_and_resumed(self):
        words, lists = make(6)

        def run():
            out = None
            for _ in range(N):
                e = enumerate(zip(words, lists))
                out = []
                for i, (w, l) in e:
                    out.append(w)
                    if i == 2:
                        break
                out.extend(w for _, (w, _) in e)
            return out

        self.assertEqual(run(), words)


if __name__ == "__main__":
    unittest.main()
