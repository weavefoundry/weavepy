"""`min` and `max` with Python key functions whose keys compare natively
(tuples of lengths and strings, floats with NaN, mixed ints and floats)
or through user comparisons, and compiled key bodies that call `len` on
the common containers, a subclass with its own `__len__`, and an object
without a length: every result matches the full comparison, and ties keep
the first extremum."""

import unittest

N = 2000


class Rev:
    def __init__(self, v):
        self.v = v

    def __lt__(self, other):
        return self.v > other.v

    def __gt__(self, other):
        return self.v < other.v


class LongStr(str):
    def __len__(self):
        return 100


class MinMaxKeyNativeTests(unittest.TestCase):
    def test_tuple_keys(self):
        words = "the quick brown fox jumps over the lazy dog".split()
        key = lambda w: (len(w), w)
        for _ in range(N):
            self.assertEqual(max(words, key=key), "quick")
            self.assertEqual(min(words, key=key), "dog")

    def test_ties_keep_first(self):
        words = ["bb", "aa", "cc", "dd"]
        key = lambda w: len(w)
        for _ in range(N):
            self.assertEqual(max(words, key=key), "bb")
            self.assertEqual(min(words, key=key), "bb")

    def test_float_and_nan_keys(self):
        nan = float("nan")
        xs = [1.5, nan, 3.0, 2]
        key = lambda x: x
        for _ in range(N):
            self.assertEqual(max(xs, key=key), 3.0)
            self.assertEqual(min(xs, key=key), 1.5)
        self.assertIs(max([nan, 1.0], key=key), nan)

    def test_mixed_and_user_keys(self):
        for _ in range(N):
            self.assertEqual(max([1, 2.5, 2], key=lambda x: x), 2.5)
            self.assertEqual(max([3, 1, 2], key=lambda x: Rev(x)), 1)
            self.assertEqual(max([3, 1, 2], key=lambda x: (Rev(x),)), 1)

    def test_uncomparable_keys_raise(self):
        with self.assertRaises(TypeError):
            max([1, "a"], key=lambda x: x)
        with self.assertRaises(TypeError):
            max([1, 2], key=lambda x: (x, None) if x == 1 else (1, "a"))

    def test_len_in_key_bodies(self):
        key = lambda x: len(x)
        items = ["abc", [1, 2], (1, 2, 3, 4), {"a": 1}, b"xy", {1, 2, 3, 4, 5}]
        for _ in range(N):
            self.assertEqual(max(items, key=key), {1, 2, 3, 4, 5})
            self.assertEqual(min(items, key=key), {"a": 1})
            self.assertEqual(max(["ab", LongStr("x")], key=key), "x")
            self.assertEqual(len(LongStr("x")), 100)
        with self.assertRaises(TypeError):
            max([1, 2], key=key)

    def test_len_of_non_ascii(self):
        key = lambda s: len(s)
        for _ in range(N):
            self.assertEqual(max(["héllo", "naïve!", "日本語"], key=key), "naïve!")


if __name__ == "__main__":
    unittest.main()
