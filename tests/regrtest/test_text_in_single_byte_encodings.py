"""The single-byte codecs: whole texts, errors, and maps of a program's own."""
import codecs
import hashlib
import unittest

NAMES = """cp037 cp1006 cp1026 cp1125 cp1140 cp1250 cp1251 cp1252 cp1253 cp1254
cp1255 cp1256 cp1257 cp1258 cp273 cp424 cp437 cp500 cp720 cp737 cp775 cp850
cp852 cp855 cp856 cp857 cp858 cp860 cp861 cp862 cp863 cp864 cp865 cp866 cp869
cp874 cp875 hp_roman8 iso8859_10 iso8859_11 iso8859_13 iso8859_14 iso8859_15
iso8859_16 iso8859_2 iso8859_3 iso8859_4 iso8859_5 iso8859_6 iso8859_7
iso8859_8 iso8859_9 koi8_r koi8_t koi8_u kz1048 mac_cyrillic mac_greek
mac_iceland mac_latin2 mac_roman mac_turkish palmos ptcp154 tis_620""".split()

# The first eight digits of the MD5 of every byte's character, and of every
# seventh character's bytes, for each codec.
DIGESTS = {
    "cp037": ("db49b8e6", "ccec4460"),
    "cp1006": ("316bab59", "5efa2532"),
    "cp1026": ("5c4a1700", "75fa7ba0"),
    "cp1125": ("491e2a21", "b8bcd1ba"),
    "cp1140": ("834f7c3f", "ccec4460"),
    "cp1250": ("16a0f65b", "bc1697f9"),
    "cp1251": ("2ee69520", "08dae804"),
    "cp1252": ("7778d41b", "92e95608"),
    "cp1253": ("300a2f46", "64c0078a"),
    "cp1254": ("4fb0f31c", "aeca729b"),
    "cp1255": ("d5ebf68c", "d9a4fe26"),
    "cp1256": ("60239790", "1227c1ec"),
    "cp1257": ("08d05eb6", "50747987"),
    "cp1258": ("eb662d3b", "22beecb6"),
    "cp273": ("2c815801", "42871696"),
    "cp424": ("e453db21", "b3d3da7e"),
    "cp437": ("c7ecc9ad", "909e3bf1"),
    "cp500": ("a08015c1", "5c20f8d2"),
    "cp720": ("475aad8e", "23ab8558"),
    "cp737": ("03319737", "d7f71713"),
    "cp775": ("7e118d3c", "7a7fdc14"),
    "cp850": ("5d48262d", "4e0219fe"),
    "cp852": ("86935d11", "64d31e2f"),
    "cp855": ("0807527f", "94127f66"),
    "cp856": ("f5d3867a", "49cd1d38"),
    "cp857": ("18d45d62", "f72b7928"),
    "cp858": ("12364be9", "4e0219fe"),
    "cp860": ("32c55736", "38bf0d88"),
    "cp861": ("f793725a", "53d34f0d"),
    "cp862": ("936e0170", "e9489e69"),
    "cp863": ("103e7f20", "35a0bd9f"),
    "cp864": ("46a68b52", "1a78c633"),
    "cp865": ("eae61cad", "909e3bf1"),
    "cp866": ("760caeed", "05fc41f6"),
    "cp869": ("5eee54b3", "69b37a70"),
    "cp874": ("6bb68c20", "d470c5c7"),
    "cp875": ("6241e879", "9013c58a"),
    "hp_roman8": ("e84a89bf", "8f7a19c8"),
    "iso8859_10": ("e88244e0", "a345ec72"),
    "iso8859_11": ("b2499a8e", "a25dcd4f"),
    "iso8859_13": ("3aca836b", "eb0b2bcc"),
    "iso8859_14": ("c8eccdb1", "1adbce11"),
    "iso8859_15": ("49cb09b0", "2ba2e771"),
    "iso8859_16": ("9aa16683", "c51d1968"),
    "iso8859_2": ("0eea505b", "b8b298a9"),
    "iso8859_3": ("49a7f6d9", "6d140de5"),
    "iso8859_4": ("817fb72a", "e2b4c0b1"),
    "iso8859_5": ("72f769b8", "fce87fd0"),
    "iso8859_6": ("16629e54", "d6f31969"),
    "iso8859_7": ("19a4b89d", "c31972d5"),
    "iso8859_8": ("33c46bf1", "c95e849b"),
    "iso8859_9": ("8dfba79c", "e4adfe6d"),
    "koi8_r": ("25b098d0", "c79e9db1"),
    "koi8_t": ("b5ba1429", "43b68f57"),
    "koi8_u": ("7021d1de", "013f3798"),
    "kz1048": ("bf4119c8", "866d6577"),
    "mac_cyrillic": ("d16bccbb", "93319355"),
    "mac_greek": ("9513539c", "6cb93742"),
    "mac_iceland": ("8722adaa", "24f91b85"),
    "mac_latin2": ("8ac331b4", "9505a8af"),
    "mac_roman": ("802f42f4", "71803983"),
    "mac_turkish": ("ce529e8a", "e416762b"),
    "palmos": ("6ab291c1", "4e958a42"),
    "ptcp154": ("2419001a", "bd7a4e01"),
    "tis_620": ("d3711d56", "c62807e0"),
}


def md5(data):
    return hashlib.md5(data).hexdigest()[:8]


def digests(name):
    text = bytes(range(256)).decode(name, "replace")
    some = "".join(chr(c) for c in range(0, 0x10000, 7)
                   if not 0xD800 <= c < 0xE000)
    return (md5(text.encode()),
            md5(some.encode(name, "ignore") + (text + some).encode(name, "replace")))


class Codecs(unittest.TestCase):
    def test_every_byte(self):
        for name in NAMES:
            with self.subTest(name):
                self.assertEqual(digests(name), DIGESTS[name])

    def test_there_and_back(self):
        for name in NAMES:
            text = bytes(range(256)).decode(name, "ignore")
            for text in (text, "abc " * 9 + text[-1], text[-1] + "abcdefghi",
                         text[-1], "a", "", (text[-3:] + "ab") * 50):
                with self.subTest(name, text=text):
                    data = text.encode(name)
                    self.assertEqual(len(data), len(text))
                    self.assertEqual(data.decode(name), text)
                    self.assertEqual(codecs.decode(data, name), text)
                    self.assertEqual(codecs.getencoder(name)(text),
                                     (data, len(text)))
                    self.assertEqual(codecs.getdecoder(name)(data),
                                     (text, len(data)))

    def test_what_a_codec_lacks(self):
        for name in NAMES:
            with self.subTest(name):
                for bad in ("\u4e00", "\U0001f600", "\udc80"):
                    text = "abc" + bad + "d"
                    with self.assertRaises(UnicodeEncodeError) as caught:
                        text.encode(name)
                    e = caught.exception
                    self.assertEqual((e.encoding, e.start, e.end, e.reason),
                                     ("charmap", 3, 4,
                                      "character maps to <undefined>"))
                    self.assertEqual(text.encode(name, "ignore").decode(name),
                                     "abcd")
        with self.assertRaises(UnicodeDecodeError) as caught:
            b"abcdefghij\x81k".decode("cp1252")
        self.assertEqual(caught.exception.start, 10)
        self.assertEqual(b"abcdefghij\x81k".decode("cp1252", "replace"),
                         "abcdefghij\ufffdk")
        self.assertEqual(b"abcdefghij\x81k".decode("cp1252", "surrogateescape"),
                         "abcdefghij\udc81k")
        self.assertEqual("ab\udc81k".encode("cp1252", "surrogateescape"),
                         b"ab\x81k")
        self.assertEqual("a\u4e00b".encode("cp850", "backslashreplace"),
                         b"a\\u4e00b")


class Maps(unittest.TestCase):
    def test_a_table(self):
        table = "".join(chr(0x400 + b) for b in range(255)) + "\ufffe"
        for _ in range(3):
            self.assertEqual(codecs.charmap_decode(b"\0\1\2", "strict", table),
                             ("\u0400\u0401\u0402", 3))
            with self.assertRaises(UnicodeDecodeError):
                codecs.charmap_decode(b"\0\xff", "strict", table)
            self.assertEqual(codecs.charmap_decode(b"\0\xff", "ignore", table),
                             ("\u0400", 2))
        self.assertEqual(codecs.charmap_decode(b"\0\1\2", "replace", "ab"),
                         ("ab\ufffd", 3))
        self.assertEqual(codecs.charmap_decode(b"\0\1", "strict", "\ud800b"),
                         ("\ud800b", 2))
        self.assertEqual(codecs.charmap_decode(b"\0\1", "strict", "\U0001f600b"),
                         ("\U0001f600b", 2))

    def test_many_tables(self):
        for turn in range(2):
            for n in range(70):
                table = "".join(chr(n * 256 + b + 1) for b in range(256))
                self.assertEqual(
                    codecs.charmap_decode(b"\x05\x80", "strict", table)[0],
                    chr(n * 256 + 6) + chr(n * 256 + 129))

    def test_a_dict(self):
        for _ in range(3):
            enc = {97: 1, 98: b"xyz", 99: None, 0x4e00: 255}
            self.assertEqual(codecs.charmap_encode("a\u4e00a", "strict", enc),
                             (b"\x01\xff\x01", 3))
            self.assertEqual(codecs.charmap_encode("aba", "strict", enc),
                             (b"\x01xyz\x01", 3))
            self.assertEqual(codecs.charmap_encode("acd\u4e01a", "ignore", enc),
                             (b"\x01\x01", 5))
            with self.assertRaises(TypeError):
                codecs.charmap_encode("a", "strict", {97: 256})
            with self.assertRaises(TypeError):
                codecs.charmap_encode("a", "strict", {97: "b"})

    def test_a_dict_that_answers_for_itself(self):
        class Any(dict):
            def __missing__(self, key):
                return key & 63

        self.assertEqual(codecs.charmap_encode("ab", "strict", Any()),
                         (b"!\"", 2))


class Escapes(unittest.TestCase):
    def test_every_width(self):
        text = "a\\\n\x01\x7f\x80\xff\u0100\uffff\U00010000\U0010ffff"
        self.assertEqual(
            text.encode("unicode_escape"),
            b"a\\\\\\n\\x01\\x7f\\x80\\xff\\u0100\\uffff\\U00010000\\U0010ffff")
        self.assertEqual(
            text.encode("raw_unicode_escape"),
            b"a\\\n\x01\x7f\x80\xff\\u0100\\uffff\\U00010000\\U0010ffff")

    def test_a_mark_at_the_start(self):
        self.assertEqual("h\xe9\u4e00".encode("utf-8-sig"),
                         b"\xef\xbb\xbfh\xc3\xa9\xe4\xb8\x80")
        self.assertEqual("".encode("utf-8-sig"), b"\xef\xbb\xbf")
        with self.assertRaises(UnicodeEncodeError) as caught:
            "ab\ud800".encode("utf-8-sig")
        self.assertEqual(caught.exception.start, 2)


if __name__ == "__main__":
    unittest.main()
