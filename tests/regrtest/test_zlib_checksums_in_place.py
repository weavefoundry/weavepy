"""`zlib.crc32` and `zlib.adler32` called in place by compiled code.

Over a `bytes` or `bytearray` the checksums run without leaving compiled
code. Each case runs hot and must agree with CPython: running values,
negative and wide starting values, empty data, and arguments taken the
general way (a memoryview, a non-buffer).
"""

import unittest
import zlib

N = 2000


class ZlibChecksumsInPlaceTests(unittest.TestCase):
    def test_values(self):
        data = bytes(range(64))
        ba = bytearray(b"hello world" * 3)

        def run():
            out = None
            for i in range(N):
                c = zlib.crc32(data)
                out = (
                    c,
                    zlib.crc32(ba),
                    zlib.crc32(data, c),
                    zlib.crc32(b""),
                    zlib.crc32(data, -1),
                    zlib.adler32(data),
                    zlib.adler32(ba, 7),
                    zlib.adler32(b""),
                    zlib.crc32(memoryview(data)[8:]),
                )
            return out

        expected = (
            zlib.crc32(bytes(range(64))),
            zlib.crc32(b"hello world" * 3),
            zlib.crc32(bytes(range(64)), zlib.crc32(bytes(range(64)))),
            0,
            zlib.crc32(bytes(range(64)), -1),
            zlib.adler32(bytes(range(64))),
            zlib.adler32(b"hello world" * 3, 7),
            1,
            zlib.crc32(bytes(range(8, 64))),
        )
        self.assertEqual(run(), expected)
        self.assertEqual(expected[0], 0x100ECE8C)

    def test_errors(self):
        def run():
            errs = 0
            for i in range(N):
                try:
                    zlib.crc32("text")
                except TypeError:
                    errs += 1
            return errs

        self.assertEqual(run(), N)


if __name__ == "__main__":
    unittest.main()
