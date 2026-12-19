"""Searches over texts where most start positions fail.

A search finds the leftmost position an anchored match succeeds at, so
every search here is checked against that definition: the pattern's
``match`` tried at each position in turn. Each pattern is searched many
times over texts of a few thousand characters, which is the load under
which an implementation may switch to a faster way of skipping positions
that can't start a match; the answers must not change when it does.
"""

import re
import unittest


def noise(n, alphabet, seed):
    out = []
    for _ in range(n):
        seed = (seed * 3877 + 29573) % 139968
        out.append(alphabet[seed % len(alphabet)])
    return "".join(out)


DNA = noise(2400, "acgt", 7)
WORDS = noise(2400, "ab cde\nfgh,. 0123xyzABCQ_-", 11)
MIXED = (noise(700, "abc ", 3) + "Foo123 bar-baz\n" + noise(700, "xyz\n", 5)
         + "the quick brown fox; THE END\n" + noise(700, "01 a.b", 9)
         + "<a href='x'>link</a> foo@bar.org 2026-12-18")

PATTERNS = [
    r"agggtaaa|tttaccct",
    r"[cgt]gggtaaa|tttaccc[acg]",
    r"a[act]ggtaaa|tttacc[agt]t",
    r"ag[act]gtaaa|tttac[agt]ct",
    r"gg(?:ta|ac)+c",
    r"(a|c)g\1t",
    r"(?i)ACGT+A",
    r"acg(?=ta)",
    r"(?<=ga)tt[ac]",
    r"(?<!a)cc(?!g)t",
    r"t{3,5}a",
    r"(?:ac){2,}g",
    r"c++g",
    r"(?>ga|g)at",
    r"a.c.g.t",
    r"g+?t{2}",
    r"\bfg\w*",
    r"\b[A-Z]\w+\b",
    r"\d{2,}x",
    r"[a-c]+,\s",
    r"^cde",
    r"(?m)^[a-h]+ ",
    r"(?m)\d+$",
    r"h$",
    r"\w+@\w+\.\w+",
    r"<(\w+)[^>]*>.*?</\1>",
    r"(?s)fox.*END",
    r"\d{4}-\d\d-\d\d",
    r"(?i)the\s+(?:end|quick)",
    r"(?x) [xyz]{3} \n [xyz]",
    r"\Bz\B",
    r"(ab|ba)(c| )+\1",
    r"[^a-z\s]{3,}",
    r"(?i)[q-s]_?\d",
    r"x(?:y|z)*?Q",
    r"(?:(?:ab)+|c)d\W",
    r"\.(?:org|com)\b",
    r"0(1|2|3)+ ",
    r"\A[a-c ]+?Foo",
    r"(?a)\w\W\w\W\d",
]

TEXTS = [DNA, WORDS, MIXED]


def reference(pat, text, pos=0, endpos=None):
    """Every non-overlapping match, by anchored attempts alone."""
    if endpos is None:
        endpos = len(text)
    out = []
    i = pos
    while i <= endpos:
        m = pat.match(text, i, endpos)
        if m is None or m.end() == m.start():
            i += 1
            continue
        out.append((m.span(), m.groups()))
        i = m.end()
    return out


def found(pat, text, pos=0, endpos=None):
    if endpos is None:
        endpos = len(text)
    return [(m.span(), m.groups())
            for m in pat.finditer(text, pos, endpos) if m.end() > m.start()]


class SearchTests(unittest.TestCase):
    def test_finditer_matches_anchored_attempts(self):
        for src in PATTERNS:
            pat = re.compile(src)
            for text in TEXTS:
                want = reference(pat, text)
                for rep in range(40):
                    self.assertEqual(found(pat, text), want, (src, rep))

    def test_bytes_patterns(self):
        for src in PATTERNS:
            if "(?a)" in src:
                continue
            pat = re.compile(src.encode("ascii"))
            for text in TEXTS:
                data = text.encode("ascii")
                want = reference(pat, data)
                for rep in range(8):
                    self.assertEqual(found(pat, data), want, (src, rep))

    def test_high_bytes(self):
        data = bytes((i * 37 + 11) % 256 for i in range(4000))
        for src in [rb"[\x80-\xff]{3}\x00", rb"(?i)[a-f]\xe9.", rb"\w\W\xff",
                    rb"\x0b|\xfe\x23", rb"[^\x00-\x7f]\d", rb"\s[\xa0-\xaf]"]:
            pat = re.compile(src)
            want = reference(pat, data)
            for rep in range(12):
                self.assertEqual(found(pat, data), want, (src, rep))

    def test_windows(self):
        for src in PATTERNS:
            pat = re.compile(src)
            for text in TEXTS:
                for pos, endpos in [(1, len(text) - 1), (700, 1500),
                                    (2100, 2140), (5, 5), (len(text), None)]:
                    want = reference(pat, text, pos, endpos)
                    for rep in range(3):
                        self.assertEqual(found(pat, text, pos, endpos), want,
                                         (src, pos, endpos))

    def test_search_from_every_hundredth_position(self):
        for src in PATTERNS[:20]:
            pat = re.compile(src)
            for text in TEXTS:
                for pos in range(0, len(text), 100):
                    want = None
                    for i in range(pos, len(text) + 1):
                        m = pat.match(text, i)
                        if m is not None:
                            want = (m.span(), m.groups())
                            break
                    got = pat.search(text, pos)
                    if got is not None:
                        got = (got.span(), got.groups())
                    self.assertEqual(got, want, (src, pos))

    def test_non_ascii_text_after_ascii_text(self):
        pat = re.compile(r"[cgt]gggtaaa|tttaccc[acg]|\u00e9t\u00e9+")
        want = reference(pat, DNA)
        for rep in range(12):
            self.assertEqual(found(pat, DNA), want)
        wide = DNA[:900] + "un \u00e9t\u00e9\u00e9 chaud" + DNA[900:]
        hits = found(pat, wide)
        self.assertEqual(hits, reference(pat, wide))
        self.assertIn(((903, 907), ()), hits)
        self.assertEqual(found(pat, DNA), want)

    def test_sub_split_and_findall(self):
        pat = re.compile(r"[cgt]gggtaaa|tttaccc[acg]")
        spans = [s for s, _ in reference(pat, DNA)]
        for rep in range(12):
            pieces = pat.split(DNA)
            self.assertEqual(len(pieces), len(spans) + 1)
            self.assertEqual(sum(map(len, pieces)),
                             len(DNA) - sum(b - a for a, b in spans))
            self.assertEqual(pat.sub("<>", DNA).count("<>"), len(spans))
            self.assertEqual(pat.findall(DNA), [DNA[a:b] for a, b in spans])
            self.assertEqual(pat.subn("", DNA)[1], len(spans))

    def test_empty_matches_keep_their_rules(self):
        # Patterns that can match nothing take every position.
        text = DNA[:600]
        for src in [r"g*", r"(?:ta)?", r"\b", r"(?=gg)", r"a*?", r"$|ggg"]:
            pat = re.compile(src)
            first = [m.span() for m in pat.finditer(text)]
            for rep in range(12):
                self.assertEqual([m.span() for m in pat.finditer(text)], first)
            self.assertEqual(pat.sub("-", text), re.sub(src, "-", text))

    def test_many_short_lines(self):
        pat = re.compile(r"(?i)\b(error|warn(?:ing)?)\b:? (\w+)")
        lines = []
        want = []
        for i in range(4000):
            if i % 97 == 5:
                lines.append("job %d Warning: disk%d full" % (i, i))
                want.append((i, "Warning", "disk%d" % i))
            elif i % 211 == 9:
                lines.append("ERROR timeout after %d ms" % i)
                want.append((i, "ERROR", "timeout"))
            else:
                lines.append("job %d done in %d ms, no errors" % (i, i * 3))
        got = []
        for i, line in enumerate(lines):
            m = pat.search(line)
            if m:
                got.append((i, m.group(1), m.group(2)))
        self.assertEqual(got, want)

    def test_one_long_scan(self):
        text = "ab" * 60000 + "abcabd" + "ba" * 10
        for rep in range(4):
            m = re.search(r"abc(?:ab)d", text)
            self.assertEqual(m.span(), (120000, 120006))
            self.assertIsNone(re.search(r"abcabe|bbb|aab", text))
            want = sum(text.startswith("bab", i) for i in range(len(text)))
            self.assertEqual(len(re.findall(r"b(?=ab)a", text)), want)


if __name__ == "__main__":
    unittest.main()
