"""`str.split(sep)` of short lines by a one-character separator and
`str.strip()` with and without characters, against a slow reference:
every separator position across lengths that straddle 8-byte words,
`maxsplit`, non-ASCII text, and empty fields."""

import random
import unittest


def ref_split(s, sep, maxsplit=-1):
    out, start, i = [], 0, 0
    while i < len(s):
        if s[i] == sep and (maxsplit < 0 or len(out) < maxsplit):
            out.append(s[start:i])
            start = i + 1
        i += 1
    out.append(s[start:])
    return out


def ref_strip(s, chars=None):
    if chars is None:
        keep = lambda c: not c.isspace()
    else:
        keep = lambda c: c not in chars
    lo, hi = 0, len(s)
    while lo < hi and not keep(s[lo]):
        lo += 1
    while hi > lo and not keep(s[hi - 1]):
        hi -= 1
    return s[lo:hi]


class ShortSplitTest(unittest.TestCase):
    def test_every_position(self):
        for n in range(0, 70):
            base = "x" * n
            for at in range(n):
                s = base[:at] + "," + base[at + 1:]
                self.assertEqual(s.split(","), ref_split(s, ","), (n, at))
            for k in (2, 3, 7):
                s = "".join("," if i % k == 0 else "y" for i in range(n))
                self.assertEqual(s.split(","), ref_split(s, ","), (n, k))
                for m in (0, 1, 2, 5):
                    self.assertEqual(s.split(",", m), ref_split(s, ",", m), (n, k, m))

    def test_random_lines(self):
        rnd = random.Random(7)
        alphabet = "ab,;: \t\x00\x7f\x80" + "\u00e9\u4e2d"
        for _ in range(3000):
            n = rnd.randrange(0, 70)
            s = "".join(rnd.choice(alphabet) for _ in range(n))
            for sep in ",;: ":
                self.assertEqual(s.split(sep), ref_split(s, sep), (s, sep))
            self.assertEqual(s.split(",", 1), ref_split(s, ",", 1), s)

    def test_identity_and_types(self):
        s = "no separators here"
        r = s.split(",")
        self.assertEqual(r, [s])
        self.assertIs(r[0], s)
        self.assertEqual("a,b".split(","), ["a", "b"])
        self.assertEqual(",".split(","), ["", ""])
        self.assertEqual("".split(","), [""])

    def test_strip(self):
        rnd = random.Random(11)
        alphabet = " \t\n\r\x0b\x0c\x1c\x1f ab\u00a0\u3000x"
        for _ in range(3000):
            n = rnd.randrange(0, 20)
            s = "".join(rnd.choice(alphabet) for _ in range(n))
            self.assertEqual(s.strip(), ref_strip(s), repr(s))
            self.assertEqual(s.lstrip(), s[len(s) - len(s.lstrip()):])
            self.assertEqual(s.strip("ab "), ref_strip(s, "ab "), repr(s))
            self.assertEqual(s.rstrip("x\t"), s[:len(s.rstrip("x\t"))])
        t = "kept"
        self.assertIs(t.strip(), t)
        self.assertEqual("\x7fz\x7f".strip("\x7f"), "z")
        self.assertEqual("\x00a\x00".strip("\x00"), "a")


if __name__ == "__main__":
    unittest.main()
