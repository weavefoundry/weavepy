"""Calls of a `typed=True` `functools.lru_cache` wrapper in hot loops, as
`fnmatch` makes them.

Hits and misses must count as CPython counts them; `1`, `1.0`, `True`
and a `str` subclass's equal value must each keep their own entry; calls
with more arguments than the native probe takes, keyword calls, and
arguments it can't key must still find their entries.
"""

import fnmatch
import functools
import unittest


class Sub(str):
    pass


class Eq:
    """Compares equal to 7 (an argument the native probe can't key)."""

    def __hash__(self):
        return hash(7)

    def __eq__(self, other):
        return other == 7


class LruTypedProbe(unittest.TestCase):
    def test_sole_argument(self):
        calls = []

        @functools.lru_cache(maxsize=64, typed=True)
        def f(x):
            calls.append(x)
            return (type(x).__name__, x)

        for i in range(3000):
            self.assertEqual(f("p%d" % (i % 10)), ("str", "p%d" % (i % 10)))
            self.assertEqual(f(i % 5), ("int", i % 5))
        self.assertEqual(len(calls), 15)
        info = f.cache_info()
        self.assertEqual((info.hits, info.misses, info.currsize), (6000 - 15, 15, 15))
        self.assertEqual(f(1.0), ("float", 1.0))
        self.assertEqual(f(True), ("bool", True))
        self.assertEqual(f(1), ("int", 1))
        self.assertEqual(f(Sub("p1")), ("Sub", "p1"))
        self.assertEqual(f("p1"), ("str", "p1"))
        self.assertEqual(f.cache_info().currsize, 18)

    def test_several_arguments(self):
        @functools.lru_cache(maxsize=None, typed=True)
        def g(*args, **kw):
            return len(args), tuple(map(type, args)), tuple(sorted(kw))

        for i in range(2000):
            k = i % 4
            self.assertEqual(g(k, "a"), (2, (int, str), ()))
            self.assertEqual(g(k, "a", b"b", (1, 2)), (4, (int, str, bytes, tuple), ()))
            self.assertEqual(g(k, 1, 2, 3, 4), (5, (int,) * 5, ()))
            self.assertEqual(g(k, x=1), (1, (int,), ("x",)))
        info = g.cache_info()
        self.assertEqual((info.misses, info.currsize), (16, 16))
        self.assertEqual(info.hits, 8000 - 16)

    def test_bounded_recency(self):
        @functools.lru_cache(maxsize=2, typed=True)
        def h(x):
            return x * 2

        for _ in range(500):
            self.assertEqual(h("a"), "aa")
            self.assertEqual(h("b"), "bb")
        h("c")
        h("b")
        h("a")
        info = h.cache_info()
        self.assertEqual((info.hits, info.misses, info.currsize), (999, 4, 2))

    def test_mixed_keys(self):
        @functools.lru_cache(maxsize=None, typed=True)
        def k(x):
            return "v%r" % (type(x).__name__,)

        e = Eq()
        k(e)
        for _ in range(300):
            self.assertEqual(k(7), "v'int'")
            self.assertEqual(k(e), "v'Eq'")
            self.assertEqual(k(7.0), "v'float'")
        info = k.cache_info()
        self.assertEqual((info.hits, info.misses, info.currsize), (898, 3, 3))

    def test_fnmatch_loop(self):
        for i in range(3000):
            self.assertTrue(fnmatch.fnmatchcase("module_%d.py" % i, "mod*.py"))
            self.assertFalse(fnmatch.fnmatchcase("x.txt", "mod*.py"))
            self.assertTrue(fnmatch.fnmatchcase(b"a.c", b"*.c"))


if __name__ == "__main__":
    unittest.main()
