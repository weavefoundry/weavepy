"""str.split() with no separator over text past ASCII: every space CPython
knows splits, and nothing else does."""

import sys
import unittest

SPACES = [chr(c) for c in range(sys.maxunicode + 1) if chr(c).isspace()]


def naive(s, limit=-1):
    out = []
    i, n = 0, len(s)
    while True:
        while i < n and s[i].isspace():
            i += 1
        if i == n:
            return out
        if limit >= 0 and len(out) == limit:
            out.append(s[i:])
            return out
        start = i
        while i < n and not s[i].isspace():
            i += 1
        out.append(s[start:i])


class SplitTests(unittest.TestCase):
    def test_every_space(self):
        self.assertEqual(len(SPACES), 29)
        for sp in SPACES:
            s = sp + "a\u4e16" + sp + sp + "\U0001f600b" + sp
            self.assertEqual(s.split(), ["a\u4e16", "\U0001f600b"])
            self.assertEqual(s.split(None, 1), ["a\u4e16", "\U0001f600b" + sp])
            self.assertEqual(s.split(maxsplit=0), [s.lstrip()])

    def test_neighbours_of_the_spaces(self):
        # Characters that share a lead byte with a space, or come next to one.
        for sp in SPACES:
            for c in (ord(sp) - 1, ord(sp) + 1):
                if c < 0 or chr(c).isspace():
                    continue
                s = "x" + chr(c) + "y \u00a0" + chr(c)
                self.assertEqual(s.split(), ["x" + chr(c) + "y", chr(c)])

    def test_against_a_plain_scan(self):
        pieces = ["a", "\u00e9", "\u4e16\u754c", "\U0001f600", "\u2010",
                  "\u3001", "\u1681", "\u00a1", "bc"]
        seed = 7
        for _ in range(400):
            text = []
            for _ in range(12):
                seed = (seed * 1103515245 + 12345) % (1 << 31)
                k = seed >> 16
                text.append(SPACES[k % 29] if k % 3 == 0
                            else pieces[k % len(pieces)])
            s = "".join(text) + "\u00e9"
            self.assertEqual(s.split(), naive(s))
            for limit in (0, 1, 3):
                self.assertEqual(s.split(None, limit), naive(s, limit))

    def test_edges(self):
        self.assertEqual("\u3000".split(), [])
        self.assertEqual("\u2003 \u00a0".split(), [])
        self.assertEqual("\u00e9".split(), ["\u00e9"])
        self.assertEqual("\ud800 \udfff".split(), ["\ud800", "\udfff"])


if __name__ == "__main__":
    unittest.main()
