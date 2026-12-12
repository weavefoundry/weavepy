"""binascii's base64 calls with their keyword flags given in place.

b2a_base64(data, newline=...) and a2b_base64(data, strict_mode=...) read
a bool flag where it lies and encode or decode the data's bytes without a
copy; any other flag goes by its truth.
"""

import base64
import binascii
import unittest


class Base64FlagLanesTest(unittest.TestCase):
    def test_encode(self):
        for _ in range(2000):
            r = base64.b64encode(b"hello world!")
        self.assertEqual(r, b"aGVsbG8gd29ybGQh")
        for data in (b"", b"a", b"ab", b"abc", bytearray(b"abcd"),
                     memoryview(b"abcde")):
            want = base64.b64encode(bytes(data))
            self.assertEqual(binascii.b2a_base64(data, newline=False), want)
            self.assertEqual(binascii.b2a_base64(data, newline=True),
                             want + b"\n")
            self.assertEqual(binascii.b2a_base64(data), want + b"\n")
            self.assertEqual(binascii.b2a_base64(data, newline=0), want)
            self.assertEqual(binascii.b2a_base64(data, newline=[1]),
                             want + b"\n")
        self.assertEqual(base64.b64encode(b"\xff\xfe", altchars=b"-_"),
                         b"__4=")
        with self.assertRaises(TypeError):
            binascii.b2a_base64("text", newline=False)

    def test_decode(self):
        for _ in range(2000):
            r = base64.b64decode("aGVsbG8gd29ybGQh")
        self.assertEqual(r, b"hello world!")
        for src in (b"YWJj", "YWJj", bytearray(b"YWJj"), b"YW Jj", "YWJ=",
                    b"YQ==", b""):
            want = binascii.a2b_base64(bytes(src, "ascii")
                                       if isinstance(src, str) else bytes(src))
            self.assertEqual(binascii.a2b_base64(src), want)
            self.assertEqual(binascii.a2b_base64(src, strict_mode=False),
                             want)
            self.assertEqual(binascii.a2b_base64(src, strict_mode=0), want)
        self.assertEqual(base64.b64decode(b"YWJj", validate=True), b"abc")
        with self.assertRaises(binascii.Error):
            binascii.a2b_base64(b"YW Jj", strict_mode=True)
        with self.assertRaises(binascii.Error):
            binascii.a2b_base64("YW Jj", strict_mode=1)
        with self.assertRaises(binascii.Error):
            base64.b64decode(b"YWJ", validate=True)
        with self.assertRaises(ValueError):
            binascii.a2b_base64("\u00e9", strict_mode=False)


if __name__ == "__main__":
    unittest.main()
