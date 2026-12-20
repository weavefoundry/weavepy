"""Patterns that are any text and then a literal at the end of the string
(`(?s:.*\\.py)\\Z`, what `fnmatch` makes of `*.py`) match as the general
matcher does: with positions and end positions, in every mode, over str
and bytes subjects, with newlines and non-ASCII characters, and through
`fnmatch`; near shapes (a capture group, no DOTALL, `$`, a lazy repeat,
IGNORECASE) keep their own answers."""
import fnmatch
import re
import unittest

SUBJECTS = ["a.py", ".py", "py", "", "x.pyc", "x.py\n", "x\n.py", "\u00e9t\u00e9.py",
            "\u4e2d.py", "a.py.py", "a.PY", "dir/sub/file.py", "\n\n.py"]


def expect_match(s, lit, pos=0, endpos=None):
    end = len(s) if endpos is None else min(endpos, len(s))
    pos = min(pos, len(s))
    if end - pos >= len(lit) and s[end - len(lit):end] == lit and pos <= end:
        return (pos, end)
    return None


class SuffixShapeTest(unittest.TestCase):
    def test_modes(self):
        p = re.compile(r"(?s:.*\.py)\Z")
        for rounds in range(30):
            for s in SUBJECTS:
                want = expect_match(s, ".py")
                for fn in (p.match, p.fullmatch, p.search):
                    m = fn(s)
                    self.assertEqual(m.span() if m else None, want, (fn, s))
                    self.assertEqual(bool(fn(s)), want is not None)
                if want:
                    m = p.match(s)
                    self.assertEqual(m.group(), s)
                    self.assertEqual(m.groups(), ())
                    self.assertIsNone(m.lastindex)
                    self.assertEqual(m.start(), 0)
                    self.assertEqual(m.end(), len(s))

    def test_positions(self):
        p = re.compile(r"(?s:.*\.py)\Z")
        s = "ab.py.py"
        for pos in range(len(s) + 2):
            for endpos in range(len(s) + 2):
                want = expect_match(s, ".py", pos, endpos)
                m = p.match(s, pos, endpos)
                self.assertEqual(m.span() if m else None, want, (pos, endpos))
                m = p.search(s, pos, endpos)
                self.assertEqual(m.span() if m else None, want, (pos, endpos))

    def test_iteration_and_substitution(self):
        p = re.compile(r"(?s:.*\.py)\Z")
        self.assertEqual(p.findall("a.py"), ["a.py"])
        self.assertEqual(p.findall("a.pyx"), [])
        self.assertEqual([m.span() for m in p.finditer("a\nb.py")], [(0, 6)])
        self.assertEqual(p.sub("X", "a.py"), "X")
        self.assertEqual(p.sub("X", "a.pyc"), "a.pyc")
        self.assertEqual(p.split("a.py"), ["", ""])
        self.assertEqual(p.subn("X", "q.py"), ("X", 1))

    def test_bytes(self):
        p = re.compile(rb"(?s:.*\.py)\Z")
        self.assertEqual(p.match(b"x.py").span(), (0, 4))
        self.assertIsNone(p.match(b"x.pyc"))
        self.assertEqual(p.search(b"\xff\n.py").span(), (0, 5))
        self.assertIsNone(p.match(b"py"))
        with self.assertRaises(TypeError):
            p.match("x.py")

    def test_near_shapes(self):
        cap = re.compile(r"(?s:(.*)\.py)\Z")
        self.assertEqual(cap.match("ab.py").group(1), "ab")
        self.assertEqual(cap.match("ab.py").lastindex, 1)
        nodot = re.compile(r".*\.py\Z")
        self.assertIsNone(nodot.match("a\n.py"))
        self.assertEqual(nodot.search("a\n.py").span(), (2, 5))
        dollar = re.compile(r"(?s:.*\.py)$")
        self.assertEqual(dollar.match("a.py\n").span(), (0, 4))
        lazy = re.compile(r"(?s:.*?\.py)\Z")
        self.assertEqual(lazy.match("a.py.py").span(), (0, 7))
        icase = re.compile(r"(?s:.*\.py)\Z", re.IGNORECASE)
        self.assertEqual(icase.match("A.PY").span(), (0, 4))
        bare = re.compile(r"(?s:.*)\Z")
        self.assertEqual(bare.match("abc").span(), (0, 3))
        self.assertEqual(bare.match("").span(), (0, 0))
        self.assertEqual(re.compile(r"(?s:.*x)\Z").match("aax").span(), (0, 3))

    def test_prefix_and_suffix(self):
        pats = {r"(?s:test.*\.py)\Z": ("test", ".py"),
                r"(?s:test_.*)\Z": ("test_", ""),
                r"(?s:ab.*ba)\Z": ("ab", "ba")}
        subjects = ["test.py", "test_a.py", "testpy", "atest.py", "test_",
                    "test_\n", "tes.py", "aba", "abba", "ab\nba", "xabba",
                    "", "test"]
        for rounds in range(30):
            for pat, (a, b) in pats.items():
                p = re.compile(pat)
                for s in subjects:
                    for pos in (0, 1):
                        for endpos in (None, len(s) - 1):
                            e = len(s) if endpos is None else max(endpos, 0)
                            ok = (pos <= e and e - pos >= len(a) + len(b)
                                  and s[pos:pos + len(a)] == a
                                  and s[e - len(b):e] == b)
                            args = (s, pos) if endpos is None else (s, pos, endpos)
                            m = p.match(*args)
                            self.assertEqual(m.span() if m else None,
                                             (pos, e) if ok else None,
                                             (pat, s, pos, endpos))
                            m = p.fullmatch(*args)
                            self.assertEqual(m.span() if m else None,
                                             (pos, e) if ok else None)
                    # A search may start past the prefix's first place.
                    m = p.search(s)
                    k = next((k for k in range(len(s) + 1)
                              if len(s) - k >= len(a) + len(b)
                              and s[k:k + len(a)] == a
                              and s.endswith(b)), None)
                    self.assertEqual(m.span() if m else None,
                                     (k, len(s)) if k is not None else None,
                                     (pat, s))

    def test_fnmatch(self):
        names = ["a.py", "b.txt", "c.py", "d.pyc", ".py", "e.py\n", "f\n.py"]
        for rounds in range(30):
            self.assertEqual(fnmatch.filter(names, "*.py"),
                             ["a.py", "c.py", ".py", "f\n.py"])
            self.assertTrue(fnmatch.fnmatchcase("x.tar.gz", "*.gz"))
            self.assertFalse(fnmatch.fnmatchcase("x.tar.gz", "*.tar"))
            self.assertTrue(fnmatch.fnmatchcase("x.py", "*"))
            self.assertTrue(fnmatch.fnmatchcase("dir/x.py", "*.py"))
            self.assertTrue(fnmatch.fnmatchcase("test_x.py", "test*.py"))
            self.assertFalse(fnmatch.fnmatchcase("tes.py", "test*.py"))
            self.assertTrue(fnmatch.fnmatchcase("test_", "test_*"))
            self.assertEqual(fnmatch.filter(["test_a", "best_a", "test_"],
                                            "test_*"), ["test_a", "test_"])


if __name__ == "__main__":
    unittest.main()
