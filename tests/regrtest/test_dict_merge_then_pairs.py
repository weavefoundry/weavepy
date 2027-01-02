"""A dict display that merges a mapping and then lists pairs
(`{**d, "k": v}`) keeps CPython's result when compiled code adds the pairs
straight into the merged dict: order, a listed key replacing a merged one,
keys of every kind, and values released when replaced."""

import gc
import unittest

N = 3000


def repeat(f):
    """`f()` run often enough for compiled code to take the display; every
    result must equal the first, in the same order."""
    first = f()
    for _ in range(N):
        r = f()
        if r != first or list(r.items()) != list(first.items()):
            raise AssertionError((first, r))
    return first


class Released:
    count = 0

    def __del__(self):
        Released.count += 1


class Key(str):
    pass


class MergeThenPairsTests(unittest.TestCase):
    def test_order_and_replacement(self):
        d = {"a": 1, "b": 2, "c": 3}
        r = repeat(lambda: {**d, "d": 4})
        self.assertEqual(list(r.items()), [("a", 1), ("b", 2), ("c", 3), ("d", 4)])
        r = repeat(lambda: {**d, "b": 20, "e": 5})
        self.assertEqual(list(r.items()), [("a", 1), ("b", 20), ("c", 3), ("e", 5)])
        # (A key listed twice: the last value, at the first place.)
        r = repeat(lambda: {**d, "x": 1, "y": 2, "x": 3})
        self.assertEqual(list(r.items()), [("a", 1), ("b", 2), ("c", 3), ("x", 3), ("y", 2)])
        self.assertEqual(d, {"a": 1, "b": 2, "c": 3})

    def test_fresh_dict_each_time(self):
        d = {"a": 1}
        seen = [{**d, "b": i} for i in range(N)]
        self.assertEqual([s["b"] for s in seen], list(range(N)))
        self.assertTrue(all(s is not d for s in seen))
        self.assertEqual(d, {"a": 1})

    def test_many_pairs(self):
        d = {"a": 0}
        r = repeat(lambda: {**d, "k1": 1, "k2": 2, "k3": 3, "k4": 4, "k5": 5,
                            "k6": 6, "k7": 7, "k8": 8, "k9": 9})
        self.assertEqual(list(r), ["a"] + [f"k{i}" for i in range(1, 10)])

    def test_int_and_mixed_keys(self):
        d = {1: "one", 2: "two"}
        self.assertEqual(repeat(lambda: {**d, 2: "TWO", 3: "three"}),
                         {1: "one", 2: "TWO", 3: "three"})
        self.assertEqual(repeat(lambda: {**d, "s": 0}), {1: "one", 2: "two", "s": 0})
        # (Equal keys of other types: the merged key stays, the value is
        # replaced.)
        r = repeat(lambda: {**d, True: "t", 2.0: "f"})
        self.assertEqual(list(r.items()), [(1, "t"), (2, "f")])
        self.assertIs(type(list(r)[0]), int)
        r = repeat(lambda: {**{True: "t"}, 1: "one"})
        self.assertEqual(list(r.items()), [(True, "one")])
        big = 2**80
        self.assertEqual(repeat(lambda: {**{big: 1}, big: 2}), {big: 2})
        self.assertEqual(repeat(lambda: {**{(1, 2): 1}, "a": 2}), {(1, 2): 1, "a": 2})
        r = repeat(lambda: {**{Key("a"): 1}, "a": 2})
        self.assertIs(type(list(r)[0]), Key)
        self.assertEqual(r, {"a": 2})

    def test_other_mappings(self):
        class M:
            def keys(self):
                return ["a", "b"]

            def __getitem__(self, k):
                return k * 2

        self.assertEqual(repeat(lambda: {**M(), "b": 0, "c": 1}), {"a": "aa", "b": 0, "c": 1})
        self.assertEqual(repeat(lambda: {**{}, "a": 1}), {"a": 1})

    def test_replaced_values_released(self):
        gc.collect()
        d = {"a": 1}
        before = Released.count
        for _ in range(N):
            # (The merged value is replaced, the listed one replaced in
            # turn: two released per display, then the display itself.)
            r = {**{"a": Released()}, "a": Released(), "a": 1}
            self.assertEqual(r, {"a": 1})
        self.assertEqual(Released.count - before, 2 * N)
        self.assertEqual(d, {"a": 1})

    def test_errors(self):
        for _ in range(N // 10):
            with self.assertRaises(TypeError):
                {**{"a": 1}, []: 2}
            with self.assertRaises(TypeError):
                {**[1], "a": 2}


if __name__ == "__main__":
    unittest.main()
