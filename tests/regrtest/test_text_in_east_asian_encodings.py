"""The East Asian codecs: whole texts, mixed ones, errors, and streams."""
import codecs
import hashlib
import io
import unittest

SAMPLES = {
    "euc_jp": "\u65e5\u672c\u8a9e\u306e\u30c6\u30ad\u30b9\u30c8",
    "shift_jis": "\u65e5\u672c\u8a9e\u306e\u30c6\u30ad\u30b9\u30c8\uff71",
    "cp932": "\u65e5\u672c\u8a9e\u306e\u30c6\u30ad\u30b9\u30c8\uff71\u2460",
    "shift_jis_2004": "\u65e5\u672c\u8a9e\u304b\u309a\xe9",
    "shift_jisx0213": "\u65e5\u672c\u8a9e\u304b\u309a\xe9",
    "euc_jis_2004": "\u65e5\u672c\u8a9e\u304b\u309a\uff71\u4e02",
    "euc_jisx0213": "\u65e5\u672c\u8a9e\u304b\u309a\uff71\u9b1d",
    "iso2022_jp": "\u65e5\u672c\u8a9e\u306e\xa5",
    "iso2022_jp_1": "\u65e5\u672c\u8a9e\u4e02",
    "iso2022_jp_2": "\u65e5\u672c\u8a9e\ud55c\uad6d\u4f60",
    "iso2022_jp_3": "\u65e5\u672c\u8a9e\u304b\u309a",
    "iso2022_jp_2004": "\u65e5\u672c\u8a9e\u304b\u309a",
    "iso2022_jp_ext": "\u65e5\u672c\u8a9e\uff71\uff72",
    "gb2312": "\u4e2d\u6587\u6587\u672c",
    "gbk": "\u4e2d\u6587\u6587\u672c\u4e02",
    "gb18030": "\u4e2d\u6587\u6587\u672c\u4e02\u3400\U0001f600\xed",
    "hz": "\u4e2d\u6587\u6587\u672c",
    "big5": "\u4e2d\u6587\u6587\u672c",
    "cp950": "\u4e2d\u6587\u6587\u672c",
    "big5hkscs": "\u4e2d\u6587\xca\u0304\xea\xca\U00020021",
    "euc_kr": "\ud55c\uad6d\uc5b4\ub8d4",
    "cp949": "\ud55c\uad6d\uc5b4\ub8d4",
    "johab": "\ud55c\uad6d\uc5b4\u3131\u3164",
    "iso2022_kr": "\ud55c\uad6d\uc5b4",
}

# The first eight digits of the MD5 of each codec's bytes for every 11th
# character up to U+FFFF, and of its text for every 5th pair of bytes.
DIGESTS = {
    "euc_jp": ("1ba7af88", "f16b123a"),
    "shift_jis": ("8aca82fc", "af4b021f"),
    "cp932": ("e3d7d5d9", "b756e1e4"),
    "shift_jis_2004": ("07373704", "979be6ba"),
    "shift_jisx0213": ("339fa9a3", "e5a3ccbf"),
    "euc_jis_2004": ("77629753", "4bf7d17b"),
    "euc_jisx0213": ("8dfe9c0a", "d55f094f"),
    "iso2022_jp": ("44d300b3", "233d4b3c"),
    "iso2022_jp_1": ("a234e741", "233d4b3c"),
    "iso2022_jp_2": ("b817a842", "233d4b3c"),
    "iso2022_jp_3": ("f7280bf5", "233d4b3c"),
    "iso2022_jp_2004": ("afa832ce", "233d4b3c"),
    "iso2022_jp_ext": ("0c2fe5ac", "233d4b3c"),
    "gb2312": ("33ff2b59", "7ebf97fb"),
    "gbk": ("e858b096", "d93b8deb"),
    "gb18030": ("84547b7f", "acb20215"),
    "hz": ("223014c3", "77765cef"),
    "big5": ("eb9890aa", "743890b2"),
    "cp950": ("d8f28a70", "f4004d03"),
    "big5hkscs": ("a727f7ae", "9b4b76d7"),
    "euc_kr": ("5d9838fa", "c3c6b198"),
    "cp949": ("aa1cff84", "8b3c6127"),
    "johab": ("9cdf6196", "8f99f721"),
    "iso2022_kr": ("e6fa8035", "d06deb0c"),
}


def every_11th():
    return [chr(c) for c in range(0x80, 0x10000, 11) if not 0xD800 <= c < 0xE000]


def md5(data):
    return hashlib.md5(data).hexdigest()[:8]


def digests(name):
    out = b"/".join(c.encode(name, "ignore") for c in every_11th())
    pairs = [bytes((a, b, 0x40)) for a in range(0x80, 0x100)
             for b in range(a % 5, 0x100, 5)]
    text = "/".join(p.decode(name, "ignore") for p in pairs)
    return md5(out), md5(text.encode())


class Whole(unittest.TestCase):
    def test_there_and_back(self):
        for name, sample in SAMPLES.items():
            text = (sample + "abc ~\\\n"[:4] + "\n") * 40
            with self.subTest(name):
                for _ in range(3):
                    data = text.encode(name)
                    self.assertEqual(data.decode(name), text)
                self.assertEqual(
                    b"".join(codecs.iterencode(text, name)).decode(name), text)

    def test_every_eleventh_character(self):
        for name in SAMPLES:
            with self.subTest(name):
                self.assertEqual(digests(name), DIGESTS[name])

    def test_known_characters_in_a_row_are_as_alone(self):
        for name in SAMPLES:
            if name.startswith(("iso2022", "hz")):
                continue  # (their bytes depend on what came before)
            alone = [c.encode(name, "ignore") for c in every_11th()]
            text = "".join(every_11th())
            with self.subTest(name):
                self.assertEqual(text.encode(name, "ignore"), b"".join(alone))
                self.assertEqual(text.encode(name, "ignore"), b"".join(alone))

    def test_plain_text(self):
        plain = "".join(map(chr, range(128))).replace("\\", "").replace("~", "")
        plain = plain.replace("\x0e", "").replace("\x0f", "").replace("\x1b", "")
        for name in SAMPLES:
            with self.subTest(name):
                self.assertEqual(plain.encode(name), plain.encode())
                self.assertEqual(plain.encode().decode(name), plain)


class Errors(unittest.TestCase):
    def test_what_no_encoding_has(self):
        for name, sample in SAMPLES.items():
            if name == "gb18030":
                continue
            text = sample * 3 + "\u0e01" + sample
            with self.subTest(name):
                for _ in range(2):
                    with self.assertRaises(UnicodeEncodeError) as caught:
                        text.encode(name)
                    e = caught.exception
                    self.assertEqual((e.start, e.end), (len(sample) * 3,
                                                        len(sample) * 3 + 1))
                    self.assertEqual(e.encoding, name)
                    self.assertEqual(e.reason, "illegal multibyte sequence")
                    self.assertEqual(
                        text.encode(name, "replace").decode(name),
                        sample * 3 + "?" + sample)
                    self.assertEqual(
                        text.encode(name, "xmlcharrefreplace").decode(name),
                        sample * 3 + "&#3585;" + sample)

    def test_a_lone_surrogate(self):
        for name, sample in SAMPLES.items():
            text = sample * 2 + "\ud800" + sample
            with self.subTest(name):
                with self.assertRaises(UnicodeEncodeError) as caught:
                    text.encode(name)
                self.assertEqual(caught.exception.start, len(sample) * 2)
                self.assertEqual(text.encode(name, "ignore").decode(name),
                                 sample * 3)

    def test_a_handler_that_goes_back(self):
        places = []

        def back(e):
            places.append(e.start)
            return ("!", 0 if len(places) == 1 else e.end)

        codecs.register_error("test.back", back)
        text = "\u65e5\u672c\u0e01\u8a9e"
        self.assertEqual(text.encode("euc_jp", "test.back").decode("euc_jp"),
                         "\u65e5\u672c!\u65e5\u672c!\u8a9e")
        self.assertEqual(places, [2, 2])

    def test_a_bad_second_byte(self):
        self.assertEqual(b"~{0\xa100~}".decode("hz", "replace"), "\ufffd\ufffd\u978d")
        self.assertEqual(b"\xda\xd4".decode("johab"), "\u3164")
        with self.assertRaises(UnicodeDecodeError) as caught:
            b"'\x85".decode("euc_jis_2004")
        self.assertEqual(caught.exception.reason, "incomplete multibyte sequence")
        with self.assertRaises(UnicodeDecodeError) as caught:
            b"'\xff\xff".decode("euc_jisx0213")
        self.assertEqual(caught.exception.encoding, "euc_jisx0213")

    def test_an_error_drops_what_a_decoder_held(self):
        for name, bad in (("euc_jp", b"\xff"), ("gbk", b"\xff"), ("hz", b"\xff"),
                          ("euc_jis_2004", b"\x20"), ("johab", b"\x20")):
            with self.subTest(name):
                d = codecs.getincrementaldecoder(name)()
                lead = b"~{0" if name == "hz" else b"\xb0"
                self.assertEqual(d.decode(lead), "")
                with self.assertRaises(UnicodeDecodeError):
                    d.decode(bad)
                self.assertEqual(d.getstate()[0], b"")
        d = codecs.getincrementaldecoder("gbk")()
        self.assertEqual(d.decode(b"a\xd6"), "a")
        with self.assertRaises(UnicodeDecodeError):
            d.decode(b"\xd0\xd6", True)
        self.assertEqual(d.getstate()[0], b"\xd6")

    def test_a_long_escape_sequence(self):
        d = codecs.getincrementaldecoder("iso2022_jp")()
        self.assertEqual(d.decode(b"\x1b$"), "")
        with self.assertRaises(UnicodeDecodeError) as caught:
            d.decode(b"", True)
        self.assertEqual(caught.exception.reason, "incomplete multibyte sequence")
        self.assertEqual(d.decode(b"B@$"), "\u4e16")
        d.reset()
        self.assertEqual(d.decode(b"\x1b$" + b"~" * 6), "")
        with self.assertRaises(UnicodeDecodeError) as caught:
            d.decode(b"~")
        self.assertEqual((caught.exception.end, caught.exception.reason),
                         (9, "pending buffer overflow"))
        self.assertEqual(d.getstate()[0], b"")

    def test_a_reader_names_the_place(self):
        data = SAMPLES["gbk"].encode("gbk") + b"\xd6"
        with self.assertRaises(UnicodeDecodeError) as caught:
            codecs.getreader("gbk")(io.BytesIO(data)).read()
        self.assertEqual((caught.exception.start, caught.exception.end),
                         (len(data) - 1, len(data)))


class Streams(unittest.TestCase):
    def test_in_pieces_of_every_size(self):
        for name, sample in SAMPLES.items():
            text = (sample + "ab\n") * 4
            data = text.encode(name)
            with self.subTest(name):
                for size in range(1, 8):
                    d = codecs.getincrementaldecoder(name)()
                    got = [d.decode(data[i:i + size])
                           for i in range(0, len(data), size)]
                    self.assertEqual("".join(got) + d.decode(b"", True), text)
                    e = codecs.getincrementalencoder(name)()
                    out = [e.encode(text[i:i + size])
                           for i in range(0, len(text), size)]
                    self.assertEqual(b"".join(out) + e.encode("", True), data)

    def test_files(self):
        for name, sample in SAMPLES.items():
            lines = [f"{sample}{i}\n" for i in range(3000)]
            raw = io.BytesIO()
            with self.subTest(name):
                f = io.TextIOWrapper(raw, name, newline="")
                f.writelines(lines)
                f.flush()
                f.seek(0)
                self.assertEqual(f.readlines(), lines)
                f.seek(0)
                self.assertEqual(f.read(), "".join(lines))

    def test_a_text_class_of_its_own(self):
        class Text(str):
            pass

        for name, sample in SAMPLES.items():
            with self.subTest(name):
                self.assertEqual(codecs.encode(Text(sample), name),
                                 sample.encode(name))


if __name__ == "__main__":
    unittest.main()
