"""defaultdict built with keywords, math.prod's start=, math.sumprod
and math.fsum over plain numbers, bytes.split with a bound, and keyword
calls of functions with cell variables (a parameter a nested function
reads), in warm loops."""

import collections
import math
import statistics
import string
import unittest


def celled(a, b=None, *, c=0):
    if b is None:
        def inner():
            return a + c
        return inner()
    return a + b + c


def celled_param(mapping, /, **kws):
    def get(k):
        return kws.get(k, mapping.get(k))
    return get("x"), get("y")


class DefaultdictKeywordsTest(unittest.TestCase):
    def test_constructions(self):
        base = {"a": 0, "b": 2}
        for _ in range(300):
            d = collections.defaultdict(int, a=1)
            self.assertEqual(d, {"a": 1})
            self.assertIs(d.default_factory, int)
            d["z"] += 1
            self.assertEqual(d["z"], 1)
            e = collections.defaultdict(list, base, a=5)
            self.assertEqual(list(e.items()), [("a", 5), ("b", 2)])
            self.assertEqual(e["q"], [])
            f = collections.defaultdict(None, k=3)
            self.assertIsNone(f.default_factory)
            with self.assertRaises(KeyError):
                f["missing"]
            g = collections.defaultdict(a=1)
            self.assertEqual(g, {"a": 1})
            self.assertIsNone(g.default_factory)
        with self.assertRaises(TypeError):
            collections.defaultdict(3, a=1)

    def test_subclass(self):
        class D(collections.defaultdict):
            pass
        for _ in range(100):
            d = D(set, a=1)
            self.assertIs(type(d), D)
            self.assertEqual(d["n"], set())


class MathSumsTest(unittest.TestCase):
    def test_prod_start(self):
        xs = [5, 3, 8, 1]
        for _ in range(300):
            self.assertEqual(math.prod(xs, start=2), 240)
            self.assertEqual(math.prod([], start=7), 7)
            r = math.prod([1.5, 2], start=2)
            self.assertEqual((r, type(r)), (6.0, float))
            self.assertEqual(math.prod((2, 3), start=0.5), 3.0)
            self.assertEqual(math.prod([2] * 70, start=3), 3 * 2 ** 70)
            self.assertEqual(math.prod(xs, start="ab"[0:0]), "")
        with self.assertRaises(TypeError):
            math.prod(xs, begin=2)

    def test_sumprod(self):
        for _ in range(300):
            self.assertEqual(math.sumprod([5, 3, 8, 1], [1, 2, 3, 4]), 39)
            self.assertEqual(math.sumprod((1.5, 2.0), (2.0, 4.0)), 11.0)
            self.assertEqual(math.sumprod([1, 2.5], [2.0, 2]), 7.0)
            self.assertEqual(math.sumprod([0.1] * 10, [1] * 10), 1.0)
            self.assertEqual(math.sumprod([2 ** 62, 2 ** 62], [2, 2]), 2 ** 64)
            self.assertEqual(math.sumprod([True, 2], [3, 4]), 11)
            self.assertEqual(math.sumprod([1.0, 3], [2.0, 5]), 17.0)
            self.assertEqual(math.sumprod([], []), 0)
        with self.assertRaises(ValueError):
            math.sumprod([1, 2], [3])

    def test_fsum(self):
        for _ in range(300):
            r = math.fsum([1, 1, 1, 1])
            self.assertEqual((r, type(r)), (4.0, float))
            self.assertEqual(math.fsum([]), 0.0)
            self.assertEqual(math.fsum([2 ** 53, 1, 1]), 9007199254740994.0)
            self.assertEqual(math.fsum([2 ** 60 + 1, -(2 ** 60)]), 0.0)
            self.assertEqual(math.fsum((10 ** 15, -3, 7)), 1000000000000004.0)
            self.assertEqual(math.fsum([0.1] * 10), 1.0)

    def test_fmean_weights(self):
        xs = [5, 3, 8, 1]
        for _ in range(300):
            self.assertEqual(statistics.fmean(xs, weights=[1, 1, 1, 1]), 4.25)
            self.assertEqual(statistics.fmean(xs, [1, 0, 0, 1]), 3.0)
            self.assertEqual(statistics.fmean(xs, weights=(0.5, 0.5, 0, 0)), 4.0)
        with self.assertRaises(statistics.StatisticsError):
            statistics.fmean(xs, weights=[1, 2])


class BytesSplitBoundTest(unittest.TestCase):
    def test_bounded(self):
        long = b"x" * 300 + b"--" + b"y" * 300
        for _ in range(300):
            self.assertEqual(b"a b c".split(b" ", 1), [b"a", b"b c"])
            self.assertEqual(b"a b c".split(sep=b" ", maxsplit=1), [b"a", b"b c"])
            self.assertEqual(b"a,,b,".split(b",", 0), [b"a,,b,"])
            self.assertEqual(b"a,,b,".split(b",", 2), [b"a", b"", b"b,"])
            self.assertEqual(b"abab".split(b"ab", 5), [b"", b"", b""])
            self.assertEqual(b"".split(b"x", 3), [b""])
            self.assertEqual(long.split(b"--", 1), [b"x" * 300, b"y" * 300])
            self.assertEqual((b"aaa" * 100).split(b"aa", 7)[:2], [b"", b""])
            self.assertEqual(b"a b".split(b" ", -1), [b"a", b"b"])
        with self.assertRaises(ValueError):
            b"a".split(b"", 1)


class KeywordCallsWithCellsTest(unittest.TestCase):
    def test_cells(self):
        for i in range(300):
            self.assertEqual(celled(1, b=2), 3)
            self.assertEqual(celled(i, c=1), i + 1)
            self.assertEqual(celled(a=i, b=1, c=1), i + 2)
            self.assertEqual(celled_param({"x": 1, "y": 2}, y=i), (1, i))

    def test_template(self):
        t = string.Template("$a $b ${c}")
        for i in range(300):
            self.assertEqual(t.safe_substitute(a=i), f"{i} $b ${{c}}")
            self.assertEqual(t.safe_substitute({"b": 2}, a=1, c=3), "1 2 3")
            self.assertEqual(t.substitute(a=1, b=2, c=i), f"1 2 {i}")


if __name__ == "__main__":
    unittest.main()
