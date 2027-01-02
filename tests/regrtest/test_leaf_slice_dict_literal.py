"""Frameless leaf evaluations of `seq[a:b]` with computed bounds and of
dict literals: slices of strings, lists, tuples and bytes with negative,
missing and out-of-range bounds; a non-int bound's TypeError; dict
literals of string, int, float, bool, None and tuple keys, a duplicate key
(the first key kept, the last value), values that are fresh objects, an
unhashable key's TypeError, and an instance key (its `__hash__` runs), as
the general call gives them."""

import unittest


def mid(s, a, b):
    return s[a:b]


def head(s, n):
    return s[:n]


def point(x, y):
    return {"x": x, "y": y, 1: [x], (1, 2): None, 2.5: True}


def dup(v):
    return {1: "a", 1.0: v, True: "c"}


def keyed(k, v):
    return {k: v}


class K:
    def __init__(self, n):
        self.n = n

    def __hash__(self):
        return self.n

    def __eq__(self, o):
        return isinstance(o, K) and o.n == self.n


class LeafSliceDictLiteral(unittest.TestCase):
    def test_slices(self):
        out = []
        for i in range(3000):
            out.append((mid("abcdef", 1, -1), mid([1, 2, 3, 4], -3, 99), mid((1, 2, 3), 2, 1),
                        mid(b"xyz", 0, i % 4), head("hello", i % 7)))
        self.assertEqual(out[5], ("bcde", [2, 3, 4], (), b"x", "hello"))
        self.assertEqual(out[3][4], "hel")
        for i in range(500):
            with self.assertRaises(TypeError):
                mid("abc", "x", 2)
        self.assertEqual(mid("abc", None, 2), "ab")

    def test_dict_literals(self):
        out = []
        for i in range(3000):
            out.append((point(i, "y"), dup(i), keyed("k", [i])))
        p = out[7][0]
        self.assertEqual(p, {"x": 7, "y": "y", 1: [7], (1, 2): None, 2.5: True})
        self.assertIsNot(out[7][0][1], out[8][0][1])
        d = out[9][1]
        self.assertEqual(d, {1: "c"})
        self.assertIs(type(list(d)[0]), int)
        self.assertEqual(out[2][2], {"k": [2]})
        for i in range(500):
            with self.assertRaises(TypeError):
                keyed([1], 2)
            self.assertEqual(keyed(K(i), i)[K(i)], i)


if __name__ == "__main__":
    unittest.main()
