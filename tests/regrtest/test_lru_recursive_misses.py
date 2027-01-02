"""Recursive functools.lru_cache functions that miss as they recurse.

A wrapped function whose compiled leaf evaluation gives up (its inner
calls miss the cache) runs framed at once; results, statistics and
recursion errors must stay CPython's.
"""

import functools
import sys
import unittest


@functools.lru_cache(maxsize=None)
def fib(n):
    return n if n < 2 else fib(n - 1) + fib(n - 2)


@functools.lru_cache(maxsize=8)
def ways(n):
    if n < 0:
        return 0
    if n == 0:
        return 1
    return ways(n - 1) + ways(n - 2) + ways(n - 3)


class LruRecursiveMissesTest(unittest.TestCase):
    def test_cleared_each_round(self):
        for _ in range(2000):
            fib.cache_clear()
            self.assertEqual(fib(20), 6765)
        info = fib.cache_info()
        self.assertEqual(info.misses, 21)
        self.assertEqual(info.hits, 18)
        self.assertEqual(info.currsize, 21)

    def test_bounded_cache(self):
        for _ in range(500):
            ways.cache_clear()
            self.assertEqual(ways(15), 5768)
        self.assertLessEqual(ways.cache_info().currsize, 8)

    def test_recursion_limit(self):
        @functools.lru_cache(maxsize=None)
        def deep(n):
            return 0 if n == 0 else deep(n - 1) + 1

        for _ in range(200):
            deep.cache_clear()
            deep(50)
        deep.cache_clear()
        with self.assertRaises(RecursionError):
            deep(sys.getrecursionlimit() + 100)
        deep.cache_clear()
        self.assertEqual(deep(100), 100)


if __name__ == "__main__":
    unittest.main()
