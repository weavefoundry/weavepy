"""Alternations whose alternatives start with one-character lookarounds
(textwrap's word splitter, `(?<=a)c|(?!x)d|(?=\\Z)`) find what CPython's
`re` finds, at the start and end of the subject, past Latin-1 and in a
loop that runs long enough to be compiled; the spans are CPython 3.14's."""
import re
import textwrap
import unittest

PATTERNS = ['(?:-(?<=\\w-)|(?=\\s|\\Z)|(?<=[\\w!.])(?=-{2,}\\w))',
 '\\S+?(?:-(?:(?<=[^\\d\\W]{2}-)|(?<=[^\\d\\W]-[^\\d\\W]-))(?=[^\\d\\W]-?[^\\d\\W])|(?=\\s|\\Z)|(?<=[\\w!\\"\'&.,?])(?=-{2,}\\w))',
 '(?:(?<!a)b|(?<=a)c|(?!x)d|(?=\\Z))',
 '(?:x(?<=\\w)|(?<!\\s)(?=\\s)|(?=\\Z))', '(?i:(?<=[a-c])x|(?=Y)y)']

SUBJECTS = ['word word', 'well-known fact', 'a--b', 'end', 'ab ac d x', '', 'x y\u4e2d z',
 '\xe9x Yy', 'AX by cx', 'a\u0101-b c']

EXPECTED = [[[(4, 4), (9, 9)], [(4, 5), (10, 10), (15, 15)], [(1, 2), (4, 4)],
  [(3, 3)], [(2, 2), (5, 5), (7, 7), (9, 9)], [(0, 0)],
  [(1, 1), (4, 4), (6, 6)], [(2, 2), (5, 5)], [(2, 2), (5, 5), (8, 8)],
  [(2, 3), (4, 4), (6, 6)]],
 [[(0, 4), (5, 9)], [(0, 5), (5, 10), (11, 15)], [(0, 1), (1, 4)], [(0, 3)],
  [(0, 2), (3, 5), (6, 7), (8, 9)], [], [(0, 1), (2, 4), (5, 6)],
  [(0, 2), (3, 5)], [(0, 2), (3, 5), (6, 8)], [(0, 4), (5, 6)]],
 [[(3, 4), (8, 9), (9, 9)], [(13, 14), (15, 15)], [(3, 4), (4, 4)],
  [(2, 3), (3, 3)], [(4, 5), (6, 7), (9, 9)], [(0, 0)], [(6, 6)], [(5, 5)],
  [(3, 4), (8, 8)], [(3, 4), (6, 6)]],
 [[(4, 4), (9, 9)], [(10, 10), (15, 15)], [(4, 4)], [(3, 3)],
  [(2, 2), (5, 5), (7, 7), (8, 9), (9, 9)], [(0, 0)],
  [(0, 1), (1, 1), (4, 4), (6, 6)], [(1, 2), (2, 2), (5, 5)],
  [(2, 2), (5, 5), (7, 8), (8, 8)], [(4, 4), (6, 6)]],
 [[], [], [], [], [], [], [(2, 3)], [(3, 4), (4, 5)],
  [(1, 2), (4, 5), (7, 8)], []]]


class BranchLookaroundTest(unittest.TestCase):
    def test_spans(self):
        for rounds in range(40):
            for pat, want in zip(PATTERNS, EXPECTED):
                p = re.compile(pat)
                for s, spans in zip(SUBJECTS, want):
                    got = [m.span() for m in p.finditer(s)]
                    self.assertEqual(got, [tuple(x) for x in spans], (pat, s))

    def test_textwrap(self):
        text = "a well-known fact -- the end. " * 5
        want = ['a well-known fact --', 'the end. a well-known',
         'fact -- the end. a', 'well-known fact -- the',
         'end. a well-known fact', '-- the end. a well-',
         'known fact -- the end.']
        for rounds in range(40):
            self.assertEqual(textwrap.wrap(text, 23), want)
        self.assertEqual(textwrap.TextWrapper()._split("well-known x--y z"),
                         ["well-", "known", " ", "x", "--", "y", " ", "z"])

if __name__ == "__main__":
    unittest.main()
