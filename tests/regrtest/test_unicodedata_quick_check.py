"""`unicodedata.normalize` and `is_normalized` answer text that's already
in the asked form without normalizing it again.

Every Basic Multilingual Plane code point, alone and after starters it
could join, must normalize as the full algorithm does in all four forms;
text the check accepts comes back as the input object itself, as CPython
returns it, and a `str` subclass's as a plain `str`; the 3.2.0 database
must still normalize in full.
"""

import unicodedata
import unittest

FORMS = ("NFC", "NFD", "NFKC", "NFKD")
# U+10000 is a starter that never decomposes or joins, and text holding
# it skips the check, so it gives the full algorithm's answer.
TAIL = "\U00010000"
BEFORE = ("", "e", "\u1100", "\uac00", "\u0b47", "\u0627")


def full(form, s):
    return unicodedata.normalize(form, s + TAIL)[:-1]


class S(str):
    pass


class UnicodedataQuickCheck(unittest.TestCase):
    def test_every_bmp_code_point(self):
        for form in FORMS:
            bad = []
            for cp in range(0x80, 0x10000):
                c = chr(cp)
                if 0xD800 <= cp < 0xE000:
                    continue
                for b in BEFORE:
                    t = b + c
                    if unicodedata.normalize(form, t) != full(form, t):
                        bad.append((form, hex(cp), b))
                    if unicodedata.is_normalized(form, t) != (full(form, t) == t):
                        bad.append(("is", form, hex(cp), b))
            self.assertEqual(bad[:10], [])

    def test_identity_and_loops(self):
        for i in range(3000):
            s = "caf\u00e9 %d" % i
            self.assertIs(unicodedata.normalize("NFC", s), s)
            self.assertEqual(unicodedata.normalize("NFD", s), "cafe\u0301 %d" % i)
            self.assertIs(unicodedata.normalize("NFKD", "ascii"), "ascii")
            self.assertTrue(unicodedata.is_normalized("NFC", s))
            self.assertFalse(unicodedata.is_normalized("NFD", s))
            self.assertEqual(unicodedata.normalize("NFKC", "\ufb01x"), "fix")
            self.assertEqual(unicodedata.normalize("NFC", "e\u0301"), "\u00e9")
        sub = S("caf\u00e9")
        self.assertIs(type(unicodedata.normalize("NFC", sub)), str)
        self.assertEqual(unicodedata.normalize("NFC", sub), "caf\u00e9")
        self.assertEqual(unicodedata.normalize("NFD", sub), "cafe\u0301")
        self.assertEqual(unicodedata.normalize("NFC", ""), "")

    def test_old_database(self):
        old = unicodedata.ucd_3_2_0
        for _ in range(500):
            self.assertEqual(old.normalize("NFC", "caf\u00e9"), "caf\u00e9")
            self.assertEqual(old.normalize("NFD", "caf\u00e9"), "cafe\u0301")
            self.assertEqual(old.normalize("NFC", "\U0002f874"), "\u5f33")
            self.assertEqual(unicodedata.normalize("NFC", "\U0002f874"), "\u5f53")
        self.assertTrue(old.is_normalized("NFC", "abc"))

    def test_errors(self):
        with self.assertRaises(ValueError):
            unicodedata.normalize("NFX", "abc")
        with self.assertRaises(TypeError):
            unicodedata.normalize("NFC", b"abc")


if __name__ == "__main__":
    unittest.main()
