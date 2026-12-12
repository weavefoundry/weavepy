"""Frameless leaf evaluations of list literals and of tuples past three
items: their items (scalars, strings, other objects, the arguments
themselves), a fresh list each call (not shared between calls), nesting,
and the results' use as keys and sort keys, as the general call gives
them."""

import unittest


def pair_list(a, b):
    return [a, b]


def quad(a, b, c, d):
    return (a, b, c, d)


def wide(a, b):
    return (a, b, a, b, a, b, a, b)


def nested(a):
    return [a, [a, a], (a, a, a, a)]


class LeafSeqLiteral(unittest.TestCase):
    def test_values(self):
        out = []
        for i in range(3000):
            out.append((pair_list(i, "s"), quad(1, 2.5, None, "x"), wide(i, True), nested(i)))
        self.assertEqual(out[6], ([6, "s"], (1, 2.5, None, "x"), (6, True) * 4, [6, [6, 6], (6, 6, 6, 6)]))
        a, b = pair_list(1, 2), pair_list(1, 2)
        a.append(3)
        self.assertEqual(b, [1, 2])
        obj = object()
        self.assertIs(pair_list(obj, 0)[0], obj)

    def test_as_keys(self):
        words = ["bb", "a", "ccc", "dd"]
        for i in range(2000):
            r = sorted(words, key=lambda w: (len(w), w[0], w, -len(w)))
        self.assertEqual(r, ["a", "bb", "dd", "ccc"])
        d = {quad(1, 2, 3, 4): "q"}
        self.assertEqual(d[quad(1, 2, 3, 4)], "q")


if __name__ == "__main__":
    unittest.main()
