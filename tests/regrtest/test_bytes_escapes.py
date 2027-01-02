"""codecs.escape_decode and escape_encode."""
import codecs
import unittest
import warnings


class Escapes(unittest.TestCase):
    def test_decode(self):
        for data, wanted in (
                (b"", b""), (b"plain", b"plain"), (b"a\\nb", b"a\nb"),
                (br"\\\'\"\a\b\f\n\r\t\v", b"\\'\"\a\b\f\n\r\t\v"),
                (b"a\\\nb", b"ab"), (br"\0\12\1234", b"\0\n\1234"),
                (br"\x41\xfFz", b"A\xffz"), (br"\8", br"\8")):
            with warnings.catch_warnings():
                warnings.simplefilter("ignore", DeprecationWarning)
                self.assertEqual(codecs.escape_decode(data),
                                 (wanted, len(data)))
                self.assertEqual(codecs.escape_decode(bytearray(data))[0],
                                 wanted)
        self.assertEqual(codecs.escape_decode("\xe9\\n"), (b"\xc3\xa9\n", 4))

    def test_bad_hex(self):
        self.assertRaisesRegex(ValueError, "position 1",
                               codecs.escape_decode, br"a\x4")
        self.assertRaises(ValueError, codecs.escape_decode, br"\x4g", "odd")
        self.assertEqual(codecs.escape_decode(br"\x4gh", "replace")[0], b"?gh")
        self.assertEqual(codecs.escape_decode(br"\x4gh", "ignore")[0], b"gh")
        self.assertEqual(codecs.escape_decode(br"\xgh", "ignore")[0], b"gh")
        self.assertRaisesRegex(ValueError, "Trailing",
                               codecs.escape_decode, b"a\\")

    def test_warnings(self):
        for data, wanted, text in (
                (br"\z\y", br"\z\y", r'b"\z" is an invalid escape'),
                (br"\501", b"A", r'b"\501" is an invalid octal escape')):
            with warnings.catch_warnings(record=True) as seen:
                warnings.simplefilter("always")
                self.assertEqual(codecs.escape_decode(data)[0], wanted)
            self.assertEqual(len(seen), 1)
            self.assertIs(seen[0].category, DeprecationWarning)
            self.assertEqual(seen[0].filename, __file__)
            self.assertTrue(str(seen[0].message).startswith(text))
            with warnings.catch_warnings():
                warnings.simplefilter("error")
                self.assertRaises(DeprecationWarning,
                                  codecs.escape_decode, data)

    def test_encode(self):
        self.assertEqual(codecs.escape_encode(b"a'\"\\\t\r\n\0\x7f\xff~ "),
                         (br"a\'" b'"' br"\\\t\r\n\x00\x7f\xff~ ", 12))
        self.assertRaises(TypeError, codecs.escape_encode, "a")
        self.assertRaises(TypeError, codecs.escape_encode, bytearray(b"a"))
        for i in range(256):
            data = bytes([i]) * 3
            self.assertEqual(
                codecs.escape_decode(codecs.escape_encode(data)[0])[0], data)


if __name__ == "__main__":
    unittest.main()
