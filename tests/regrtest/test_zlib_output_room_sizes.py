"""zlib round trips whose output overflows the first, input-sized output
room: incompressible and highly compressible data, streaming objects with
each flush mode, and decompression capped by max_length, in loops long
enough for every tier."""

import os
import random
import unittest
import zlib

N = 200


def noise(n, seed=7):
    r = random.Random(seed)
    return bytes(r.randrange(256) for _ in range(n))


class OutputRooms(unittest.TestCase):
    def test_one_shot(self):
        samples = [b"", b"a", b"hello world " * 20, noise(300), noise(20_000),
                   b"\0" * 1_000_000]
        for _ in range(N // 20):
            for data in samples:
                c = zlib.compress(data)
                self.assertEqual(zlib.decompress(c), data)
                for level in (0, 1, 9):
                    self.assertEqual(zlib.decompress(zlib.compress(data, level)), data)

    def test_small_in_loop(self):
        data = b"hello world " * 20
        for _ in range(N * 10):
            self.assertEqual(zlib.decompress(zlib.compress(data)), data)

    def test_stream_flushes(self):
        data = noise(50_000) + b"x" * 50_000
        for _ in range(N // 20):
            for mode in (zlib.Z_NO_FLUSH, zlib.Z_SYNC_FLUSH, zlib.Z_FULL_FLUSH):
                co = zlib.compressobj()
                parts = []
                for i in range(0, len(data), 7_000):
                    parts.append(co.compress(data[i:i + 7_000]))
                    if mode != zlib.Z_NO_FLUSH:
                        parts.append(co.flush(mode))
                parts.append(co.flush())
                self.assertEqual(zlib.decompress(b"".join(parts)), data)

    def test_max_length(self):
        data = b"abc" * 100_000
        c = zlib.compress(data)
        for _ in range(N // 20):
            d = zlib.decompressobj()
            out = d.decompress(c, 100)
            self.assertEqual(out, data[:100])
            while d.unconsumed_tail:
                out += d.decompress(d.unconsumed_tail, 50_000)
            out += d.flush()
            self.assertEqual(out, data)

    def test_raw_and_gzip_wbits(self):
        data = os.urandom(5000) + b"z" * 5000
        for _ in range(N // 20):
            for wbits in (-15, 15, 31):
                co = zlib.compressobj(wbits=wbits)
                c = co.compress(data) + co.flush()
                self.assertEqual(zlib.decompress(c, wbits), data)


if __name__ == "__main__":
    unittest.main()
