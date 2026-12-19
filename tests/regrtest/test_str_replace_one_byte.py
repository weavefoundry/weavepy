"""`str.replace` of one ASCII character by another, which copies the text
once and changes each match in place, keeps CPython's results: counts
(none, some, all, negative), no match, matches at both ends, non-ASCII
text around them, subclasses, and the other shapes beside it."""

import unittest

N = 300


class S(str):
    pass


class ReplaceOneByteTests(unittest.TestCase):
    def check(self, s, a, b, *count):
        want = "".join(b if c == a else c for c in s) if not count or count[0] < 0 else None
        for _ in range(N):
            got = s.replace(a, b, *count)
            self.assertIs(type(got), str)
            if want is not None:
                self.assertEqual(got, want)
        return got

    def test_counts(self):
        s = "the quick brown fox jumps over the lazy dog"
        self.check(s, "o", "0")
        self.check(s, "o", "0", -1)
        self.assertEqual(self.check(s, "o", "0", 0), s)
        self.assertEqual(self.check(s, "o", "0", 1), "the quick br0wn fox jumps over the lazy dog")
        self.assertEqual(self.check(s, "o", "0", 3), "the quick br0wn f0x jumps 0ver the lazy dog")
        self.assertEqual(self.check(s, "o", "0", 4), s.replace("o", "0"))
        self.assertEqual(self.check(s, "o", "0", 99), s.replace("o", "0"))
        self.assertEqual(s.replace("o", "0", count=2), "the quick br0wn f0x jumps over the lazy dog")

    def test_edges(self):
        self.check("", "a", "b")
        self.check("xyz", "a", "b")
        self.check("aaaa", "a", "b")
        self.check("abca", "a", "a")
        self.check("a", "a", "\x7f")
        self.check(" a b ", " ", "_")
        self.check("a\x00b\x00", "\x00", "-")
        # (Non-ASCII text around ASCII matches.)
        self.check("h\xe9llo w€rld \U0001f600!o", "o", "0")
        self.check("\xe9\xe9\xe9", "e", "E")
        self.check("caf\xe9 au lait", " ", "-")
        long = "ab" * 5000
        self.assertEqual(self.check(long, "a", "x"), "xb" * 5000)
        self.assertEqual(long.replace("b", "y", 2500), "ay" * 2500 + "ab" * 2500)

    def test_result_is_fresh_and_hashes(self):
        s = "hello"
        r = s.replace("l", "L")
        self.assertEqual(r, "heLLo")
        self.assertEqual(hash(r), hash("heLLo"))
        self.assertEqual({r: 1}["heLLo"], 1)
        self.assertEqual(s, "hello")
        self.assertIs(s.replace("z", "Z"), s)

    def test_subclass_and_other_shapes(self):
        self.assertIs(type(S("abc").replace("a", "b")), str)
        self.assertEqual(S("abca").replace("a", "z"), "zbcz")
        self.assertEqual("abc".replace("a", "\xe9"), "\xe9bc")
        self.assertEqual("\xe9bc\xe9".replace("\xe9", "e"), "ebce")
        self.assertEqual("abc".replace("a", ""), "bc")
        self.assertEqual("abc".replace("a", "xy"), "xybc")
        self.assertEqual("abc".replace("", "-"), "-a-b-c-")
        self.assertEqual("aXbXc".replace("X", "\U0001f600"), "a\U0001f600b\U0001f600c")


if __name__ == "__main__":
    unittest.main()
