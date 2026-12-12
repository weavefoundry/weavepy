"""Whole and sized reads of files and pipes in text and binary mode, at
sizes around the read buffers' (empty, small, 8 KB, 64 KB and beyond), in
loops long enough for every tier."""

import os
import tempfile
import unittest

N = 200
SIZES = [0, 1, 100, 8191, 8192, 8193, 65535, 65536, 65537, 300_000]


class WholeAndSizedReads(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.mkdtemp()

    def tearDown(self):
        for name in os.listdir(self.dir):
            os.unlink(os.path.join(self.dir, name))
        os.rmdir(self.dir)

    def make(self, size):
        path = os.path.join(self.dir, "f%d" % size)
        data = bytes((i * 7 + 3) % 95 + 32 for i in range(size))
        with open(path, "wb") as f:
            f.write(data)
        return path, data

    def test_whole(self):
        for size in SIZES:
            path, data = self.make(size)
            for _ in range(N // 20):
                with open(path) as f:
                    self.assertEqual(f.read(), data.decode())
                with open(path, "rb") as f:
                    self.assertEqual(f.read(), data)
                with open(path, "rb", buffering=0) as f:
                    self.assertEqual(f.readall(), data)

    def test_sized(self):
        path, data = self.make(100_000)
        for _ in range(N):
            with open(path, "rb", buffering=0) as f:
                self.assertEqual(f.read(10), data[:10])
                self.assertEqual(f.read(70_000), data[10:70_010])
                self.assertEqual(f.read(1_000_000), data[70_010:])
                self.assertEqual(f.read(5), b"")
            with open(path) as f:
                self.assertEqual(f.read(3), data[:3].decode())
                self.assertEqual(len(f.read()), 100_000 - 3)

    def test_read_after_partial(self):
        path, data = self.make(70_000)
        for _ in range(N):
            with open(path) as f:
                self.assertEqual(f.read(5), data[:5].decode())
                self.assertEqual(f.read(), data[5:].decode())
            with open(path, "rb") as f:
                self.assertEqual(f.read(9000), data[:9000])
                self.assertEqual(f.read(), data[9000:])

    @unittest.skipUnless(hasattr(os, "fork"), "needs os.fork")
    def test_pipe(self):
        for size in (0, 10, 100_000):
            r, w = os.pipe()
            pid = os.fork()
            if pid == 0:
                os.close(r)
                os.write(w, b"z" * size)
                os._exit(0)
            os.close(w)
            with os.fdopen(r, "rb", buffering=0) as f:
                self.assertEqual(f.read(), b"z" * size)
            os.waitpid(pid, 0)


if __name__ == "__main__":
    unittest.main()
