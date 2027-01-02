"""sorted() and list.sort() with a Python key function.

Compiled code may compute a pure key function's keys in place before
sorting; the order, stability, raises and side effects must match the
full sort's, in loops long enough for every tier.
"""

import functools
import unittest

N = 300
D = {"b": 2, "a": 2, "c": 3, "d": 1}
PAIRS = list(D.items())


class SortKeys(unittest.TestCase):
    def test_computed_keys(self):
        for _ in range(N):
            self.assertEqual(sorted(D.items(), key=lambda kv: (-kv[1], kv[0])),
                             [("c", 3), ("a", 2), ("b", 2), ("d", 1)])
            self.assertEqual(sorted(PAIRS, key=lambda kv: -kv[1]),
                             [("c", 3), ("b", 2), ("a", 2), ("d", 1)])
            self.assertEqual(sorted([3, -1, 2], key=lambda x: x * x),
                             [-1, 2, 3])
            self.assertEqual(sorted(["bb", "a", "ccc"], key=lambda s: -len(s)),
                             ["ccc", "bb", "a"])
            self.assertEqual(sorted([1.5, 0.5], key=lambda x: -x), [1.5, 0.5])

    def test_stability_and_reverse(self):
        for _ in range(N):
            self.assertEqual(sorted(PAIRS, key=lambda kv: kv[1] % 2),
                             [("b", 2), ("a", 2), ("c", 3), ("d", 1)])
            self.assertEqual(
                sorted(PAIRS, key=lambda kv: kv[1] % 2, reverse=True),
                [("c", 3), ("d", 1), ("b", 2), ("a", 2)])
            xs = [5, 3, 8]
            xs.sort(key=lambda x: -x)
            self.assertEqual(xs, [8, 5, 3])

    def test_named_function_and_defaults(self):
        def k(x, scale=10):
            return x % scale
        for _ in range(N):
            self.assertEqual(sorted([13, 21, 5], key=k), [21, 13, 5])
            self.assertEqual(sorted([13, 21, 5],
                                    key=functools.partial(k, scale=4)),
                             [13, 21, 5])

    def test_raises_and_mixed_keys(self):
        for _ in range(N):
            with self.assertRaises(ZeroDivisionError):
                sorted([2, 1, 0], key=lambda x: 1 / x)
            with self.assertRaises(TypeError):
                sorted([1, 2], key=lambda x: "a" if x == 1 else 2)
            with self.assertRaises(KeyError):
                sorted([{"a": 1}, {}], key=lambda d: d["a"] + 0)

    def test_effects_run_once_per_item(self):
        for _ in range(N):
            seen = []

            def key(x):
                seen.append(x)
                return -x
            self.assertEqual(sorted([1, 2, 3], key=key), [3, 2, 1])
            self.assertEqual(seen, [1, 2, 3])

    def test_key_reading_globals_and_closures(self):
        base = 100
        for i in range(N):
            off = i % 3
            self.assertEqual(sorted([1, 2, 3],
                                    key=lambda x: (x + off) % 3 - base),
                             sorted([1, 2, 3], key=lambda x: (x + off) % 3))


if __name__ == "__main__":
    unittest.main()
