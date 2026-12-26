"""Keyed sorts over int and str keys (stability, reverse, identity), sum()
of map(len, ...), reduce(operator.add, ...) over strings, and builtin
methods bound to their receivers as callbacks of zero and two arguments.
"""

import functools
import itertools
import operator
import unittest


class Box:
    def __init__(self, k, tag):
        self.k = k
        self.tag = tag


def reference_sort(items, key, reverse=False):
    # A plain insertion sort: stable, and reversed as CPython reverses.
    decorated = [(key(x), i, x) for i, x in enumerate(items)]
    out = []
    for d in decorated:
        j = len(out)
        if reverse:
            while j > 0 and out[j - 1][0] < d[0]:
                j -= 1
        else:
            while j > 0 and out[j - 1][0] > d[0]:
                j -= 1
        out.insert(j, d)
    return [d[2] for d in out]


class KeyedSorts(unittest.TestCase):
    def check(self, items, key, reverse=False):
        got = sorted(items, key=key, reverse=reverse)
        want = reference_sort(items, key, reverse)
        self.assertEqual(len(got), len(want))
        for a, b in zip(got, want):
            self.assertIs(a, b)
        lst = list(items)
        lst.sort(key=key, reverse=reverse)
        for a, b in zip(lst, want):
            self.assertIs(a, b)

    def test_int_keys_stable(self):
        rows = [(i * 7919 % 13 - 6, i) for i in range(300)]
        for rev in (False, True):
            self.check(rows, operator.itemgetter(0), rev)
            self.check(rows, lambda r: r[0], rev)

    def test_int_keys_extremes(self):
        big = [(2 ** 62, "a"), (-(2 ** 62), "b"), (0, "c"), (-1, "d"), (2 ** 62, "e"), (-(2 ** 63), "f")]
        for rev in (False, True):
            self.check(big, operator.itemgetter(0), rev)

    def test_str_keys(self):
        words = ["b", "a", "\xe9", "中", "", "ab", "a", "\U0001f600", "Z", "b"]
        rows = [(w, i) for i, w in enumerate(words)]
        for rev in (False, True):
            self.check(rows, operator.itemgetter(0), rev)

    def test_attr_keys_identity(self):
        boxes = [Box(i % 5, i) for i in range(100)]
        for rev in (False, True):
            self.check(boxes, operator.attrgetter("k"), rev)
            self.check(boxes, lambda b: b.k, rev)

    def test_mixed_keys(self):
        rows = [(1, "x"), (2.5, "y"), (True, "z"), (0, "w")]
        self.check(rows, operator.itemgetter(0))
        with self.assertRaises(TypeError):
            sorted([(1, 0), ("a", 1)], key=operator.itemgetter(0))

    def test_empty_and_one(self):
        self.assertEqual(sorted([], key=len), [])
        self.assertEqual(sorted([(3,)], key=operator.itemgetter(0)), [(3,)])


class SumOfLengths(unittest.TestCase):
    def test_strs(self):
        strs = [str(i) * (i % 4) for i in range(500)] + ["\xe9t\xe9", "中"]
        self.assertEqual(sum(map(len, strs)), sum(len(s) for s in strs))

    def test_mixed_containers(self):
        items = ["abc", [1, 2], (3,), {"a": 1}, b"xy", set([1, 2, 3]), frozenset(), range(4)]
        self.assertEqual(sum(map(len, items)), 3 + 2 + 1 + 1 + 2 + 3 + 0 + 4)

    def test_start_and_tuple(self):
        self.assertEqual(sum(map(len, ("a", "bb")), 10), 13)
        self.assertEqual(sum(map(len, ("a", "bb")), 0.5), 3.5)

    def test_error_midway(self):
        with self.assertRaises(TypeError):
            sum(map(len, ["a", 5, "b"]))

    def test_list_subclass_len_method(self):
        class L(list):
            def __len__(self):
                return 100
        self.assertEqual(sum(map(len, ["ab", L([1])])), 102)
        self.assertEqual(sum(map(list.__len__, [[1], [2, 3]])), 3)

    def test_partly_consumed(self):
        it = map(len, ["a", "bb", "ccc", "dddd"])
        next(it)
        self.assertEqual(sum(it), 9)
        self.assertEqual(list(it), [])


class ReduceStrings(unittest.TestCase):
    def test_concat(self):
        parts = [str(i) for i in range(200)] + ["\xe9", "中", ""]
        got = functools.reduce(operator.add, parts)
        self.assertEqual(got, "".join(parts))
        self.assertEqual(len(got), len("".join(parts)))
        self.assertEqual(functools.reduce(operator.add, ("a", "b"), "x"), "xab")

    def test_mixed_raises(self):
        with self.assertRaises(TypeError):
            functools.reduce(operator.add, ["a", 1])
        self.assertEqual(operator.add("ab", "cd"), "abcd")


class IndexGetterMaps(unittest.TestCase):
    def test_tuples(self):
        rows = [(i, str(i), -i) for i in range(300)]
        self.assertEqual(list(map(operator.itemgetter(1), rows)), [str(i) for i in range(300)])
        self.assertEqual(list(map(operator.itemgetter(-1), tuple(rows))), [-i for i in range(300)])
        got = list(map(operator.itemgetter(0), rows))
        self.assertIs(type(got[0]), int)

    def test_identity_kept(self):
        objs = [object() for _ in range(5)]
        rows = [(o,) for o in objs]
        for a, b in zip(map(operator.itemgetter(0), rows), objs):
            self.assertIs(a, b)

    def test_other_rows_midway(self):
        rows = [(1, 2), [3, 4], (5, 6), "ab", {1: "k"}]
        self.assertEqual(list(map(operator.itemgetter(1), rows)), [2, 4, 6, "b", "k"])

    def test_short_row_raises_and_consumes(self):
        rows = [(1, 2), (3,), (5, 6)]
        it = map(operator.itemgetter(1), rows)
        with self.assertRaises(IndexError):
            list(it)
        self.assertEqual(list(it), [6])

    def test_partly_consumed(self):
        rows = [(i, i * 2) for i in range(10)]
        it = map(operator.itemgetter(1), rows)
        self.assertEqual(next(it), 0)
        self.assertEqual(list(it), [i * 2 for i in range(1, 10)])


class BoundCallbacks(unittest.TestCase):
    def test_iter_pop_sentinel(self):
        xs = [0, 5, 4, 3]
        self.assertEqual(list(iter(xs.pop, 0)), [3, 4, 5])
        self.assertEqual(xs, [])
        ys = [1, 2]
        with self.assertRaises(IndexError):
            list(iter(ys.pop, 0))

    def test_iter_pop_loop_long(self):
        xs = list(range(1, 3000))
        out = [v for v in iter(xs.pop, 1)]
        self.assertEqual(out, list(range(2999, 1, -1)))
        self.assertEqual(xs, [])

    def test_starmap_dict_get(self):
        d = {"a": 1}
        pairs = [("a", 0), ("b", 9), ("a", None)]
        self.assertEqual(list(itertools.starmap(d.get, pairs)), [1, 9, 1])

    def test_starmap_insert_order(self):
        xs = []
        list(itertools.starmap(xs.insert, [(0, "a"), (0, "b"), (1, "c")]))
        self.assertEqual(xs, ["b", "c", "a"])

    def test_map_two_sources_bound(self):
        d = {1: "x"}
        self.assertEqual(list(map(d.get, [1, 2], ["d1", "d2"])), ["x", "d2"])


if __name__ == "__main__":
    unittest.main()
