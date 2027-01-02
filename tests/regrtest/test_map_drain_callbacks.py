"""list(map(f, xs)) with one source, and partials over native functions.

Compiled code may drain a one-source map before the caller's frame is
registered, settling the callback once; every result, raise and
side effect must match the full drain's, in loops long enough for
every tier.
"""

import functools
import gc
import operator
import sys
import unittest

N = 300
XS = [5, -3, 8, 1, -9, 2]


def inc(x):
    return x + 1


class Item:
    deaths = 0

    def __init__(self, v):
        self.v = v

    def __del__(self):
        Item.deaths += 1


class MapDrains(unittest.TestCase):
    def test_builtin_and_python_callbacks(self):
        for _ in range(N):
            self.assertEqual(list(map(abs, XS)), [5, 3, 8, 1, 9, 2])
            self.assertEqual(tuple(map(str, (1, 2))), ("1", "2"))
            self.assertEqual(list(map(inc, range(4))), [1, 2, 3, 4])
            self.assertEqual(list(map(str.upper, ["a", "b"])), ["A", "B"])
            self.assertEqual(list(map(lambda x: x * 2, XS))[-1], 4)
            self.assertEqual(list(map(operator.itemgetter(0),
                                      [(1, 2), (3, 4)])), [1, 3])
            self.assertEqual(sorted(map(abs, XS)), [1, 2, 3, 5, 8, 9])
            self.assertEqual(list(map(len, [])), [])

    def test_partials(self):
        add1 = functools.partial(operator.add, 1)
        pmax = functools.partial(max, 0)
        py = functools.partial(lambda a, b: a * 10 + b, 7)
        pint = functools.partial(int, base=2)
        for _ in range(N):
            self.assertEqual(list(map(add1, XS)), [6, -2, 9, 2, -8, 3])
            self.assertEqual(list(map(pmax, XS)), [5, 0, 8, 1, 0, 2])
            self.assertEqual(list(map(py, [1, 2])), [71, 72])
            self.assertEqual(list(map(pint, ["1", "10"])), [1, 2])
            self.assertEqual(functools.partial(operator.add, 2)(3), 5)
            self.assertEqual(functools.partial(operator.mul, "ab")(2), "abab")
            pmax2 = functools.partial(max)
            self.assertEqual(functools.reduce(pmax2, [1, 3, 2]), 3)

    def test_raises_midway(self):
        for _ in range(N):
            with self.assertRaises(TypeError):
                list(map(abs, [1, "x", 3]))
            with self.assertRaises(TypeError):
                list(map(functools.partial(operator.add, 1), [1, "x"]))
            with self.assertRaises(ZeroDivisionError):
                list(map(lambda x: 1 // x, [2, 1, 0, 3]))
            it = iter([1, "x", 3])
            with self.assertRaises(TypeError):
                list(map(abs, it))
            self.assertEqual(list(it), [3])

    def test_partly_consumed_and_reused(self):
        for _ in range(N):
            m = map(abs, XS)
            self.assertEqual(next(m), 5)
            self.assertEqual(list(m), [3, 8, 1, 9, 2])
            self.assertEqual(list(m), [])
            it = iter(XS)
            next(it)
            self.assertEqual(list(map(abs, it)), [3, 8, 1, 9, 2])
            self.assertEqual(next(it, "end"), "end")

    def test_effects_and_mutation(self):
        for _ in range(N):
            out = []
            self.assertEqual(list(map(out.append, [1, 2])), [None, None])
            self.assertEqual(out, [1, 2])
            src = [1, 2, 3, 4]
            self.assertEqual(list(map(lambda x: src.pop(), src)), [4, 3])
            self.assertEqual(src, [1, 2])
            grow = [1, 2]
            res = list(map(lambda x: x, grow))
            self.assertEqual(res, [1, 2])

    def test_items_with_finalizers(self):
        for _ in range(N):
            Item.deaths = 0
            items = [Item(1), Item(2)]
            self.assertEqual(list(map(operator.attrgetter("v"), items)),
                             [1, 2])
            del items
            gc.collect()
            self.assertEqual(Item.deaths, 2)
            self.assertEqual(list(map(lambda i: i.v, [Item(3), Item(4)])),
                             [3, 4])
            gc.collect()
            self.assertEqual(Item.deaths, 4)

    def test_frames_seen_by_callbacks(self):
        def caller():
            return list(map(lambda x: sys._getframe(1).f_code.co_name, [1]))
        for _ in range(N):
            self.assertEqual(caller(), ["caller"])


if __name__ == "__main__":
    unittest.main()
