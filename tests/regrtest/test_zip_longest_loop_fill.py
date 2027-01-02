"""`for a, b in itertools.zip_longest(xs, ys)` pairs the longer source's
items with the fill value once the shorter one ends, on either side, with
any fill value, as CPython does."""

import itertools
import unittest

N = 300


def pairs(xs, ys, **kw):
    out = []
    for a, b in itertools.zip_longest(xs, ys, **kw):
        out.append((a, b))
    return out


class ZipLongestLoopTests(unittest.TestCase):
    def test_second_longer(self):
        for _ in range(N):
            out = pairs([1, 2], [10, 20, 30, 40])
        self.assertEqual(out, [(1, 10), (2, 20), (None, 30), (None, 40)])

    def test_first_longer(self):
        for _ in range(N):
            out = pairs((1, 2, 3, 4), (10,), fillvalue=0)
        self.assertEqual(out, [(1, 10), (2, 0), (3, 0), (4, 0)])

    def test_heap_fill_value_shared(self):
        fill = []
        for _ in range(N):
            out = pairs(["a"], ["x", "y", "z"], fillvalue=fill)
        self.assertIs(out[1][0], fill)
        self.assertIs(out[2][0], fill)
        self.assertEqual(out[0], ("a", "x"))

    def test_heap_items(self):
        xs = [[1], [2], [3]]
        ys = [{"k": 1}]
        for _ in range(N):
            out = pairs(xs, ys)
        self.assertIs(out[2][0], xs[2])
        self.assertIs(out[0][1], ys[0])
        self.assertEqual(out[1][1], None)

    def test_empty_sources(self):
        for _ in range(N):
            self.assertEqual(pairs([], [1, 2]), [(None, 1), (None, 2)])
            self.assertEqual(pairs([1], []), [(1, None)])
            self.assertEqual(pairs([], []), [])

    def test_break_and_resume(self):
        for _ in range(N):
            it = itertools.zip_longest([1, 2, 3, 4], [9], fillvalue="-")
            first = []
            for a, b in it:
                first.append((a, b))
                if a == 2:
                    break
            rest = list(it)
        self.assertEqual(first, [(1, 9), (2, "-")])
        self.assertEqual(rest, [(3, "-"), (4, "-")])

    def test_strings_and_ranges(self):
        for _ in range(N):
            out = pairs("ab", range(4), fillvalue="?")
        self.assertEqual(out, [("a", 0), ("b", 1), ("?", 2), ("?", 3)])

    def test_list_grown_while_looping(self):
        for _ in range(N // 10):
            xs = [1]
            out = []
            for a, b in itertools.zip_longest(xs, [5, 6, 7]):
                out.append((a, b))
                if len(xs) < 3:
                    xs.append(a + 1 if a is not None else 0)
        self.assertEqual(out, [(1, 5), (2, 6), (3, 7)])


if __name__ == "__main__":
    unittest.main()
