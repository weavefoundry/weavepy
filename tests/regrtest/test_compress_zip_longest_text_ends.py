"""`compress` and `zip_longest` ending over text, bytes, and range cursors.

A pure step finds the end of any plain cursor, a string's, a byte
string's, or a range's included, and ends natively where letting the
cursor go runs no code. Each case runs hot and must agree with CPython:
the data running out first or the selectors running out first (the data
item taken then dropped), shared cursors, and items with finalizers that
end through the general step.
"""

import gc
import itertools
import unittest

N = 400


class Noisy:
    log = []

    def __init__(self, v):
        self.v = v

    def __del__(self):
        Noisy.log.append(self.v)


class CompressZipLongestTextEndsTests(unittest.TestCase):
    def test_compress_ends(self):
        def run():
            out = None
            for i in range(N):
                a = list(itertools.compress("abcdef", [1, 0, 1, 0, 1, 1]))
                b = list(itertools.compress("abcdef", [1, 1]))
                c = list(itertools.compress(b"xyz", (0, 1, 1, 1, 1)))
                d = list(itertools.compress(range(i % 5, 9), [True] * 3))
                out = (a, b, c, d)
            return out

        s = (N - 1) % 5
        self.assertEqual(
            run(), (["a", "c", "e", "f"], ["a", "b"], [121, 122], list(range(s, s + 3)))
        )

    def test_compress_selectors_end_takes_the_item(self):
        def run():
            out = None
            for i in range(N):
                data = iter("abcd")
                sel = iter([1, 0])
                got = list(itertools.compress(data, sel))
                out = (got, next(data, "end"), next(sel, "end"))
            return out

        # The third item was taken before the selectors ran out.
        self.assertEqual(run(), (["a"], "d", "end"))

    def test_compress_shared_and_finalizers(self):
        def run():
            out = None
            for i in range(N):
                it = iter("abcdef")
                shared = list(itertools.compress(it, it))
                Noisy.log.clear()
                got = [x.v for x in itertools.compress([Noisy(1), Noisy(2)], [0, 1])]
                gc.collect()
                out = (shared, got, sorted(Noisy.log))
            return out

        self.assertEqual(run(), (["a", "c", "e"], [2], [1, 2]))

    def test_zip_longest_ends(self):
        def run():
            out = None
            for i in range(N):
                a = list(itertools.zip_longest("abc", "de", fillvalue="-"))
                b = list(itertools.zip_longest(range(2), b"xyz"))
                c = list(itertools.zip_longest("", range(i % 3)))
                out = (a, b, c)
            return out

        k = (N - 1) % 3
        self.assertEqual(
            run(),
            (
                [("a", "d"), ("b", "e"), ("c", "-")],
                [(0, 120), (1, 121), (None, 122)],
                [(None, j) for j in range(k)],
            ),
        )

    def test_zip_longest_exhausts_sources(self):
        def run():
            out = None
            for i in range(N):
                x, y = iter("ab"), iter(range(3))
                got = list(itertools.zip_longest(x, y, fillvalue=0))
                out = (got, next(x, "end"), next(y, "end"))
            return out

        self.assertEqual(run(), ([("a", 0), ("b", 1), (0, 2)], "end", "end"))


if __name__ == "__main__":
    unittest.main()
