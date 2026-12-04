"""`s.encode()` to UTF-16 and UTF-32 by their common spellings, in hot
loops.

Every spelling and byte order must give what the codec module gives,
for ASCII, BMP, and astral text; error handlers must be accepted as
CPython accepts them; a lone surrogate must still raise or pass as the
handler says.
"""

import codecs
import unittest

TEXTS = ["", "hello", "héllo", "日本語", "a\U0001f600b", "x" * 40 + "é"]
NAMES = {
    "utf-16": "utf_16",
    "utf_16": "utf_16",
    "utf16": "utf_16",
    "utf-16-le": "utf_16_le",
    "utf-16le": "utf_16_le",
    "utf_16_le": "utf_16_le",
    "utf-16-be": "utf_16_be",
    "utf-16be": "utf_16_be",
    "utf_16_be": "utf_16_be",
    "utf-32": "utf_32",
    "utf_32": "utf_32",
    "utf32": "utf_32",
    "utf-32-le": "utf_32_le",
    "utf-32le": "utf_32_le",
    "utf_32_le": "utf_32_le",
    "utf-32-be": "utf_32_be",
    "utf-32be": "utf_32_be",
    "utf_32_be": "utf_32_be",
    "UTF-16": "utf_16",
    "Utf-32-LE": "utf_32_le",
}


class StrEncodeWideCodecs(unittest.TestCase):
    def test_spellings(self):
        for spelling, name in NAMES.items():
            for t in TEXTS:
                want = codecs.encode(t, name)
                for _ in range(100):
                    self.assertEqual(t.encode(spelling), want)
                self.assertEqual(t.encode(spelling).decode(spelling), t)

    def test_loop(self):
        for i in range(5000):
            s = "héllo" + str(i)
            self.assertEqual(s.encode("utf-16"), codecs.BOM_UTF16_LE + s.encode("utf-16-le"))

    def test_handlers(self):
        for _ in range(200):
            self.assertEqual("é".encode("utf-16", "strict"), codecs.encode("é", "utf_16"))
            self.assertEqual("é".encode("utf-32-be", errors="ignore"), b"\x00\x00\x00\xe9")
        self.assertEqual("é".encode("utf-16-le", "no-such-handler"), b"\xe9\x00")

    def test_lone_surrogate(self):
        s = "a\udc80b"
        for _ in range(200):
            with self.assertRaises(UnicodeEncodeError):
                s.encode("utf-16")
            with self.assertRaises(UnicodeEncodeError):
                s.encode("utf-32-le")
        self.assertEqual(s.encode("utf-16-le", "surrogatepass"), b"a\x00\x80\xdcb\x00")
        self.assertEqual(s.encode("utf-16-le", "ignore"), b"a\x00b\x00")


if __name__ == "__main__":
    unittest.main()
