"""`bytes.split` by one byte, which counts the matches to size the list and
cuts the pieces between them in one pass, keeps CPython's pieces: empty
pieces at the ends and between adjacent matches, no match, every byte a
match, high bytes, and the other separator shapes beside it."""

import unittest

N = 500


class BytesSplitOneByteTests(unittest.TestCase):
    def check(self, data, sep):
        want = []
        cur = bytearray()
        for b in data:
            if b == sep[0]:
                want.append(bytes(cur))
                cur = bytearray()
            else:
                cur.append(b)
        want.append(bytes(cur))
        for _ in range(N):
            got = data.split(sep)
            self.assertEqual(got, want)
            self.assertTrue(all(type(p) is bytes for p in got))

    def test_pieces(self):
        self.check(b"The quick brown fox", b" ")
        self.check(b"", b" ")
        self.check(b"abc", b" ")
        self.check(b" ", b" ")
        self.check(b"  a  b  ", b" ")
        self.check(b",,,,", b",")
        self.check(bytes(range(256)) * 3, b"\x00")
        self.check(bytes(range(256)) * 3, b"\xff")
        self.check(b"a\x80b\x80\x80c", b"\x80")
        self.check(b"x" * 5000 + b"," + b"y" * 3, b",")

    def test_other_shapes(self):
        self.assertEqual(b"a, b, c".split(b", "), [b"a", b"b", b"c"])
        self.assertEqual(b"a b  c".split(), [b"a", b"b", b"c"])
        self.assertEqual(b"a b c".split(b" ", 1), [b"a", b"b c"])
        self.assertEqual(bytearray(b"a b").split(b" "), [bytearray(b"a"), bytearray(b"b")])
        self.assertEqual(b"a b".split(bytearray(b" ")), [b"a", b"b"])
        with self.assertRaises(ValueError):
            b"a".split(b"")


if __name__ == "__main__":
    unittest.main()
