"""Buffered reads of Python raw streams, small decompressions, struct runs."""
import bz2
import io
import lzma
import struct
import sys
import tarfile
import threading
import unittest
import weakref
import zlib


class Raw(io.RawIOBase):
    """Gives its data a few bytes at a time."""

    def __init__(self, data, step=7):
        self.data, self.step, self.at, self.sizes = data, step, 0, []

    def readable(self):
        return True

    def readinto(self, b):
        self.sizes.append(len(b))
        piece = self.data[self.at:self.at + min(self.step, len(b))]
        b[:len(piece)] = piece
        self.at += len(piece)
        return len(piece)


class Keeper(Raw):
    """Keeps every buffer it was given."""

    def __init__(self, data):
        super().__init__(data)
        self.kept = []

    def readinto(self, b):
        n = super().readinto(b)
        self.kept.append(b)
        return n


class Fails(Raw):
    def readinto(self, b):
        b[:3] = b"abc"
        raise ValueError("no")


class Refills(unittest.TestCase):
    def test_pieces(self):
        data = bytes(range(256)) * 5
        for _ in range(20):
            r = io.BufferedReader(Raw(data), 64)
            self.assertEqual(r.read(10), data[:10])
            self.assertEqual(r.read(), data[10:])
            r = io.BufferedReader(Raw(data, 1000), 300)
            self.assertEqual(r.read1(5), data[:5])
            self.assertEqual(r.peek()[:4], data[5:9])
            self.assertEqual(b"".join(iter(lambda: r.read(33), b"")), data[5:])

    def test_sizes_that_change(self):
        # A buffer asked for again at another size holds as many bytes.
        for size in (100, 4000, 16, 9000, 100):
            raw = Raw(b"x" * 20000, 5000)
            r = io.BufferedReader(raw, size)
            self.assertEqual(r.read(1), b"x")
            self.assertEqual(raw.sizes, [size])

    def test_a_raw_that_keeps_its_buffer(self):
        data = b"".join(b"%06d" % i for i in range(50))
        raw = Keeper(data)
        r = io.BufferedReader(raw, 32)
        other = io.BufferedReader(Raw(b"!" * 300, 32), 32)
        out = b""
        while True:
            piece = r.read(5)
            if not piece:
                break
            out += piece
            other.read(5)
        self.assertEqual(out, data)
        self.assertGreater(len(raw.kept), 3)

    def test_a_raw_that_fails(self):
        for _ in range(20):
            r = io.BufferedReader(Fails(b""), 50)
            with self.assertRaises(ValueError) as cm:
                r.read(4)
            ok = io.BufferedReader(Raw(b"hello"), 50)
            self.assertEqual(ok.read(), b"hello")
            self.assertEqual(cm.exception.args, ("no",))

    def test_readers_over_readers(self):
        class Over(io.RawIOBase):
            def __init__(self, under):
                self.under = under

            def readable(self):
                return True

            def readinto(self, b):
                data = self.under.read(len(b) // 2 or 1)
                b[:len(data)] = data
                return len(data)

        data = bytes(range(200)) * 10
        for _ in range(5):
            r = io.BufferedReader(Raw(data, 99), 128)
            for _ in range(5):
                r = io.BufferedReader(Over(r), 128)
            self.assertEqual(r.read(), data)

    def test_threads(self):
        data = bytes(range(250)) * 20
        bad = []

        def work():
            for _ in range(10):
                if io.BufferedReader(Raw(data, 111), 256).read() != data:
                    bad.append(1)

        ts = [threading.Thread(target=work) for _ in range(4)]
        for t in ts:
            t.start()
        for t in ts:
            t.join()
        self.assertEqual(bad, [])

    def test_the_raw_is_let_go(self):
        raw = Raw(b"abc")
        ref = weakref.ref(raw)
        r = io.BufferedReader(raw, 40)
        self.assertEqual(r.read(), b"abc")
        del r, raw
        self.assertIsNone(ref())

    def test_tar(self):
        for _ in range(10):
            b = io.BytesIO()
            with tarfile.open(fileobj=b, mode="w") as t:
                for name, size in (("a", 5), ("b", 600), ("c", 0)):
                    i = tarfile.TarInfo(name)
                    i.size = size
                    t.addfile(i, io.BytesIO(b"h" * size))
            b.seek(0)
            with tarfile.open(fileobj=b) as t:
                self.assertEqual(t.getnames(), ["a", "b", "c"])
                self.assertEqual(t.extractfile("b").read(), b"h" * 600)
            with self.assertRaises(tarfile.ReadError):
                tarfile.open(fileobj=io.BytesIO(b"nothing here" * 100))


class Decompressors(unittest.TestCase):
    SIZES = (0, 1, 4095, 4096, 4097, 8192, 65535, 65536, 65537, 200000)

    def test_sizes(self):
        for mod in (bz2, lzma):
            for size in self.SIZES:
                data = (b"0123456789" * (size // 10 + 1))[:size]
                packed = mod.compress(data)
                self.assertEqual(mod.decompress(packed), data)
                self.assertEqual(mod.decompress(packed + packed), data * 2)

    def test_noise(self):
        # Data that doesn't shrink fills the compressor's output too.
        seed, out = 1, bytearray()
        for _ in range(70000):
            seed = (seed * 1103515245 + 12345) & 0x7fffffff
            out.append(seed >> 16 & 255)
        data = bytes(out)
        for mod in (bz2, lzma):
            self.assertEqual(mod.decompress(mod.compress(data)), data)

    def test_limits(self):
        data = b"ab" * 40000
        for packed, make in ((bz2.compress(data), bz2.BZ2Decompressor),
                             (lzma.compress(data), lzma.LZMADecompressor)):
            for limit in (1, 4096, 5000, 70000):
                d = make()
                out = [d.decompress(packed, max_length=limit)]
                while not d.eof:
                    self.assertLessEqual(len(out[-1]), limit)
                    out.append(d.decompress(b"", max_length=limit))
                self.assertEqual(b"".join(out), data)

    def test_pieces(self):
        data = b"some text " * 3000
        for comp, make in ((bz2.BZ2Compressor, bz2.BZ2Decompressor),
                           (lzma.LZMACompressor, lzma.LZMADecompressor)):
            c = comp()
            packed = b"".join(c.compress(data[i:i + 999]) for i in range(0, len(data), 999))
            packed += c.flush()
            d = make()
            out = b"".join(d.decompress(packed[i:i + 50]) for i in range(0, len(packed), 50))
            self.assertEqual(out, data)
            self.assertTrue(d.eof)

    def test_bad_data(self):
        with self.assertRaises(OSError):
            bz2.decompress(b"not bzip2 at all")
        with self.assertRaises(lzma.LZMAError):
            lzma.decompress(b"not xz at all, no")
        with self.assertRaises(zlib.error):
            zlib.decompress(b"nor zlib")

    @unittest.skipUnless(sys.version_info >= (3, 14), "compression.zstd is new in 3.14")
    def test_zstd(self):
        try:
            from compression import zstd
        except ImportError:
            self.skipTest("no zstd")
        for size in self.SIZES:
            data = (b"0123456789abcdef7" * (size // 17 + 1))[:size]
            packed = zstd.compress(data)
            self.assertEqual(zstd.decompress(packed), data)
            d = zstd.ZstdDecompressor()
            out = d.decompress(packed, max_length=1000)
            while not d.eof:
                out += d.decompress(b"", max_length=1000)
            self.assertEqual(out, data)


class Runs(unittest.TestCase):
    def test_struct_runs(self):
        for order in ("<", ">", "=", "!", "@"):
            for code, vals in (("B", [0, 255, 7, 128]), ("b", [-128, 127, -1, 0]),
                               ("H", [0, 65535, 258, 1]), ("h", [-32768, 32767, -2, 5]),
                               ("I", [0, 2 ** 32 - 1, 7, 9]), ("i", [-2 ** 31, 2 ** 31 - 1, 0, 1]),
                               ("l", [-5, 6, 7, 8]), ("L", [5, 6, 7, 8]),
                               ("q", [-2 ** 63, 2 ** 63 - 1, 0, 1]),
                               ("Q", [2 ** 64 - 1, 0, 2 ** 63, 1]),
                               ("d", [0.5, -0.0, 1e300, float("inf")]),
                               ("f", [0.5, -0.0, 1.5, float("-inf")]),
                               ("?", [True, False, True, True])):
                for times in (1, 3, 40):
                    fmt = "%s%d%s" % (order, 4 * times, code)
                    data = struct.pack(fmt, *vals * times)
                    got = struct.unpack(fmt, data)
                    self.assertEqual(got, tuple(vals * times))
                    self.assertEqual(repr(got), repr(tuple(vals * times)))
                    self.assertEqual(struct.unpack_from(fmt, b"zz" + data, 2), got)

    def test_mixed_fields(self):
        fmt = "<3B2x4s3h1q0H5b"
        vals = (1, 2, 3, b"text", -1, 2, -3, 1 << 40, 1, -2, 3, -4, 5)
        self.assertEqual(struct.unpack(fmt, struct.pack(fmt, *vals)), vals)
        self.assertEqual(struct.unpack("148B8x356B", bytes(range(256)) * 2),
                         tuple((bytes(range(256)) * 2)[:148] + (bytes(range(256)) * 2)[156:]))
        for bad in (b"", b"12", b"1234567"):
            with self.assertRaises(struct.error):
                struct.unpack("<3H", bad)
            with self.assertRaises(struct.error):
                struct.unpack_from("<8B", bad)

    def test_nans(self):
        nan = struct.unpack("<3d", struct.pack("<3d", *[float("nan")] * 3))
        self.assertTrue(all(x != x for x in nan))

    def test_counts(self):
        data = b"\0" * 300 + b"abcabc" + b"\0" * 5
        for kind in (bytes, bytearray):
            d = kind(data)
            self.assertEqual(d.count(b"\0"), 305)
            self.assertEqual(d.count(0), 305)
            self.assertEqual(d.count(b"c"), 2)
            self.assertEqual(d.count(b"z"), 0)
            self.assertEqual(d.count(b"\0", 298, 302), 2)
            self.assertEqual(d.count(b"\0", -5), 5)
            self.assertEqual(d.count(b"\0", 400), 0)
            self.assertEqual(d.count(b"abc"), 2)
            self.assertEqual(d.count(b"\0\0"), 152)
            self.assertEqual(d.count(b""), len(data) + 1)
            with self.assertRaises(ValueError):
                d.count(256)


if __name__ == "__main__":
    unittest.main()
