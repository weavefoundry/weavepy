"""`binascii.hexlify` with a separator and a group size from compiled
loops (str and bytes separators, groups from either end, the errors),
and `unicodedata.normalize` composing decomposed text: combining marks,
starter pairs, Hangul, blocked marks and plain text."""

import binascii
import unicodedata
import unittest

N = 3000


def run(f, *args):
    out = None
    for i in range(N):
        out = f(*args)
    return out


class Hexlify(unittest.TestCase):
    def test_separators(self):
        mac = bytes([0, 0x1A, 0x2B, 0x3C, 0x4D, 0x5E])
        self.assertEqual(run(binascii.hexlify, mac, ":"), b"00:1a:2b:3c:4d:5e")
        self.assertEqual(run(binascii.hexlify, mac, b"-"), b"00-1a-2b-3c-4d-5e")
        self.assertEqual(run(binascii.hexlify, mac, ":", 2), b"001a:2b3c:4d5e")
        self.assertEqual(run(binascii.hexlify, b"abcde", "_", 2), b"61_6263_6465")
        self.assertEqual(run(binascii.hexlify, b"abcde", "_", -2), b"6162_6364_65")
        self.assertEqual(run(binascii.hexlify, bytearray(b"ab"), " "), b"61 62")
        self.assertEqual(run(binascii.b2a_hex, b"", ":"), b"")
        self.assertEqual(run(binascii.hexlify, b"a", ":"), b"61")

    def test_errors(self):
        for sep in ("::", "", b"::", bytearray()):
            with self.assertRaisesRegex(ValueError, "length 1"):
                run(binascii.hexlify, b"ab", sep)
        with self.assertRaisesRegex(ValueError, "ASCII"):
            run(binascii.hexlify, b"ab", "\u0100")
        # (binascii takes a separator up to U+00FF as that byte.)
        self.assertEqual(run(binascii.hexlify, b"ab", "\u00e9"), b"61\xe962")
        with self.assertRaises(TypeError):
            run(binascii.hexlify, b"ab", 1)
        # (A group size of zero leaves the separator out.)
        self.assertEqual(run(binascii.hexlify, b"ab", ":", 0), b"6162")
        self.assertEqual(b"ab".hex(":", 0), "6162")


class Composition(unittest.TestCase):
    def test_nfc(self):
        cases = [
            ("cafe\u0301", "caf\u00e9"),
            ("A\u030a", "\u00c5"),
            # (A mark of a lower class after a higher one composes first.)
            ("a\u0323\u0302", "\u1ead"),
            ("a\u0302\u0323", "\u1ead"),
            # (A blocked mark stays decomposed.)
            ("a\u0301\u0301", "\u00e1\u0301"),
            ("\u1100\u1161\u11a8", "\uac01"),
            ("\u0b47\u0b3e", "\u0b4b"),
            ("plain text", "plain text"),
            ("e\u0301\u0327", "\u0229\u0301"),
        ]
        for src, want in cases:
            self.assertEqual(run(unicodedata.normalize, "NFC", src), want)
            self.assertEqual(run(unicodedata.normalize, "NFKC", src), want)
            self.assertEqual(
                unicodedata.normalize("NFD", want), unicodedata.normalize("NFD", src)
            )
        self.assertEqual(run(unicodedata.normalize, "NFKC", "\ufb01e\u0301"), "fi\u00e9")


if __name__ == "__main__":
    unittest.main()
