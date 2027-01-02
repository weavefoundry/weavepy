"""Searches for patterns that begin with literal text.

A pattern's literal prefix is found as a whole in the subject, so each
search is checked here against one built from anchored matches at every
position, over texts where the prefix nearly occurs, overlaps itself or
is followed by something the rest of the pattern refuses.
"""

import re
import unittest


def reference_search(pattern, text, pos=0, endpos=None):
    if endpos is None:
        endpos = len(text)
    for at in range(pos, endpos + 1):
        m = pattern.match(text, at, endpos)
        if m is not None:
            return m
    return None


def reference_spans(pattern, text):
    out = []
    at = 0
    while at <= len(text):
        m = reference_search(pattern, text, at)
        if m is None:
            break
        out.append(m.span())
        at = m.end() if m.end() > m.start() else m.end() + 1
    return out


PATTERNS = [
    "ag", "aa", "aaa", "aab", "abab", "abcabd", "id=", "id=(\\d+)",
    "ab\\d", "(ab)c", "a(b)c\\d", "ab(?=c)", "ab(?!c)", "abc|abd",
    "ab+", "ab*c", "abc?d", "ab[cd]e", "ab{2,3}c", "\\r\\n", "--",
    ", ", "ERROR: (.*)", "href=\"([^\"]+)\"", "aba(?:ba)*c", "ab$",
    "ab\\b", "xyzzy", "a.c", "ab.*?cd", "(?:ab){2}", "ab(c|d)e\\1",
]

TEXTS = [
    "",
    "a",
    "ab",
    "ag" * 40,
    "aaaaaaaaaaaaaaaaab aab aaab abab ababab abcabcabd",
    "acgtagctagctaggatcgatcagagagcatcgaab1 ab2 abx abcd abd abe",
    "id=12 pid=7 idx= id= id=x id=4821 path=/a\r\nERROR: disk --\r\n",
    "<a href=\"x\">y</a> <a href=\"\">z</a> href= href=\"unterminated",
    "ababababababc abac ababac abcd abbc abbbc abbbbc abcde abdeb abcec",
    "ab\nab ab\tabz abab ab",
    "x" * 300 + "ab" + "y" * 300 + "abc1" + "z" * 300,
]


class LiteralPrefixSearches(unittest.TestCase):
    def test_search_matches_reference(self):
        for src in PATTERNS:
            p = re.compile(src)
            for text in TEXTS:
                want = reference_search(p, text)
                got = p.search(text)
                self.assertEqual(got and (got.span(), got.groups()),
                                 want and (want.span(), want.groups()),
                                 (src, text[:40]))

    def test_every_match_matches_reference(self):
        for src in PATTERNS:
            p = re.compile(src)
            for text in TEXTS:
                got = [m.span() for m in p.finditer(text)]
                self.assertEqual(got, reference_spans(p, text),
                                 (src, text[:40]))

    def test_bytes_patterns(self):
        for src in PATTERNS:
            p = re.compile(src.encode("ascii"))
            for text in TEXTS:
                data = text.encode("ascii")
                got = [m.span() for m in p.finditer(data)]
                self.assertEqual(got, reference_spans(p, data),
                                 (src, text[:40]))

    def test_bytes_with_high_bytes(self):
        p = re.compile(b"\xff\xfe(\\d)")
        data = b"\xff\xff\xfe\xfe\xff\xfe7\xff\xfex\xff\xfe9"
        self.assertEqual([m.span() for m in p.finditer(data)],
                         [(4, 7), (10, 13)])
        self.assertEqual(p.findall(data), [b"7", b"9"])

    def test_windows(self):
        text = TEXTS[5]
        for src in "ag", "ab\\d", "id=(\\d+)", "aa":
            p = re.compile(src)
            for pos in range(0, len(text), 7):
                for endpos in range(pos, len(text) + 1, 5):
                    want = reference_search(p, text, pos, endpos)
                    got = p.search(text, pos, endpos)
                    self.assertEqual(got and got.span(),
                                     want and want.span(),
                                     (src, pos, endpos))

    def test_text_past_ascii(self):
        texts = [
            "caf\u00e9 ab1 \u00e9ab2 ab\u00e9 ab3",
            "\u4e2d\u6587ag\u4e2d\u6587agag ab7",
            "\u00e9\u00e9=1 \u00e9\u00e9=22 \u00e9\u00e8=3",
        ]
        for src in ("ag", "ab\\d", "ab", "\u00e9\u00e9=(\\d+)",
                    "\u4e2d\u6587ag"):
            p = re.compile(src)
            for text in texts:
                got = [m.span() for m in p.finditer(text)]
                self.assertEqual(got, reference_spans(p, text), (src, text))

    def test_case_folding_keeps_uncased_prefix(self):
        p = re.compile("12ab", re.IGNORECASE)
        text = "12AB 12ab 12aB 13ab 12 ab 12Ab12ab"
        self.assertEqual([m.span() for m in p.finditer(text)],
                         reference_spans(p, text))
        self.assertEqual(len(p.findall(text)), 5)

    def test_substitutions_and_splits(self):
        dna = "acgtagctagctaggatcgatcagagagcatcg" * 30
        self.assertEqual(re.sub("ag", "X", dna), dna.replace("ag", "X"))
        self.assertEqual(re.sub("agag", "<>", dna),
                         dna.replace("agag", "<>"))
        self.assertEqual(re.split("ag", dna), dna.split("ag"))
        self.assertEqual(re.subn("tcg", "", dna),
                         (dna.replace("tcg", ""), dna.count("tcg")))
        self.assertEqual(re.sub("tHa[Nt]", "<4>", dna), dna)
        text = "a, b,c,  d, e" * 50
        self.assertEqual(re.split(", ", text), text.split(", "))
        lines = "one\r\ntwo\rthree\n\r\nfour\r\n" * 40
        self.assertEqual(re.sub("\r\n", "\n", lines),
                         lines.replace("\r\n", "\n"))
        self.assertEqual(len(re.findall("\r\n", lines)),
                         lines.count("\r\n"))

    def test_overlapping_prefix_occurrences(self):
        # Matches may not overlap, but a refused candidate's successor
        # may start inside it.
        p = re.compile("aa(b)")
        self.assertEqual([m.span() for m in p.finditer("aaaab aab aaaa")],
                         [(2, 5), (6, 9)])
        p = re.compile("abab(c)")
        self.assertEqual([m.span() for m in p.finditer("abababc ababab")],
                         [(2, 7)])
        self.assertEqual(re.findall("aa", "aaaaa"), ["aa", "aa"])
        self.assertEqual(re.findall("(?=(aa))", "aaaaa"), ["aa"] * 4)

    def test_many_searches_of_short_lines(self):
        p = re.compile("id=(\\d+)")
        total = 0
        misses = 0
        for i in range(6000):
            line = "t=%d worker-%d %s path=/x" % (
                i, i % 7, "id=%d" % i if i % 3 else "idx=none")
            m = p.search(line)
            if m is None:
                misses += 1
            else:
                total += int(m.group(1))
        self.assertEqual(misses, 2000)
        self.assertEqual(total, sum(i for i in range(6000) if i % 3))

    def test_one_long_text(self):
        seed = 7
        chars = []
        for _ in range(60000):
            seed = (seed * 3877 + 29573) % 139968
            chars.append("acgt"[seed & 3])
        dna = "".join(chars)
        for src in "ag", "agg", "aggt[ac]", "tt(a)":
            p = re.compile(src)
            at = 0
            lit = src if src.isalpha() else None
            got = [m.start() for m in p.finditer(dna)]
            if lit:
                want = []
                while True:
                    at = dna.find(lit, at)
                    if at < 0:
                        break
                    want.append(at)
                    at += len(lit)
                self.assertEqual(got, want, src)
            else:
                for start in got[:200]:
                    self.assertIsNotNone(p.match(dna, start))
                head = dna[:3000]
                self.assertEqual([m.span() for m in p.finditer(head)],
                                 reference_spans(p, head), src)


if __name__ == "__main__":
    unittest.main()
