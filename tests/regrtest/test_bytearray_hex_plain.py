"""`bytearray.hex()` without arguments, in hot loops, matches CPython, and
the separator forms still guard the receiver as CPython's do."""

import unittest


class BytearrayHexPlain(unittest.TestCase):
    def test_plain(self):
        for i in range(3000):
            b = bytearray(b"abc")
            self.assertEqual(b.hex(), "616263")
            b.append(i & 0xFF)
            self.assertEqual(b.hex()[-2:], format(i & 0xFF, "02x"))
            self.assertEqual(bytearray().hex(), "")

    def test_separator_forms(self):
        b = bytearray(b"\x01\x02\x03\x04")
        for _ in range(1000):
            self.assertEqual(b.hex(":"), "01:02:03:04")
            self.assertEqual(b.hex("-", 2), "0102-0304")
            self.assertEqual(b.hex(sep="_", bytes_per_sep=-3), "010203_04")

    def test_resize_during_sep_len(self):
        b = bytearray(b"abcd")

        class Sep(str):
            def __len__(self):
                b.clear()
                return 1

        with self.assertRaises(BufferError):
            b.hex(Sep(":"))


if __name__ == "__main__":
    unittest.main()
