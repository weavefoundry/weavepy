"""`str.translate` of ASCII text whose table maps to ASCII strings.

An ASCII string whose entries are ASCII characters, ASCII strings of any
length, or `None` is translated byte by byte, each entry looked up once.
Each case must agree with CPython: `re.escape`'s backslashed specials,
empty and long replacements, deletions, mixed entries, a non-ASCII
replacement and a non-string entry (both taking the general loop), and
list tables.
"""

import re
import unittest

N = 500


class StrTranslateAsciiStringsTests(unittest.TestCase):
    def test_escape(self):
        def run():
            out = None
            for i in range(N):
                out = (re.escape("a.b*c?"), re.escape("plain"), re.escape("[x]{1,2}|$"))
            return out

        self.assertEqual(run(), (r"a\.b\*c\?", "plain", r"\[x\]\{1,2\}\|\$"))

    def test_mixed_entries(self):
        table = str.maketrans({"a": "AA", "b": "", "c": None, "d": "D", "e": "<e>"})

        def run():
            out = None
            for i in range(N):
                out = ("abcdef" * 2).translate(table)
            return out

        self.assertEqual(run(), "AAD<e>fAAD<e>f")

    def test_general_loop_entries(self):
        uni = str.maketrans({"a": "é", "b": "xy"})
        cp = {ord("a"): 0x263A, ord("b"): "zz"}
        bad = {ord("a"): 3.5}

        def run():
            out = None
            for i in range(N):
                err = None
                try:
                    "a".translate(bad)
                except TypeError as e:
                    err = type(e).__name__
                out = ("abab".translate(uni), "ab".translate(cp), err)
            return out

        self.assertEqual(run(), ("éxyéxy", "☺zz", "TypeError"))

    def test_list_table(self):
        table = [None] * 128
        for k in range(128):
            table[k] = chr(k).upper() * 2 if chr(k).isalpha() else chr(k)
        table[ord("!")] = None

        def run():
            out = None
            for i in range(N):
                out = "hi there!".translate(table)
            return out

        self.assertEqual(run(), "HHII TTHHEERREE")


if __name__ == "__main__":
    unittest.main()
