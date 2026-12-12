"""A stat_result's fields, tuple view and instance dict, and closing a file
after a partial read (the unread read-ahead is dropped, and the file still
reads in full when opened again), in loops long enough for every tier."""

import os
import stat
import tempfile
import unittest

N = 3000


class StatResultFields(unittest.TestCase):
    def setUp(self):
        fd, self.path = tempfile.mkstemp()
        os.write(fd, b"x" * 1234)
        os.close(fd)

    def tearDown(self):
        os.unlink(self.path)

    def test_fields(self):
        for _ in range(N):
            st = os.stat(self.path)
            self.assertEqual(st.st_size, 1234)
            self.assertTrue(stat.S_ISREG(st.st_mode))
            self.assertEqual(st[stat.ST_SIZE], 1234)
            self.assertEqual(st[0], st.st_mode)
            self.assertEqual(st[1], st.st_ino)
            self.assertEqual(st[6], st.st_size)
            self.assertEqual(st[8], int(st.st_mtime))
            self.assertEqual(len(st), 10)
            self.assertAlmostEqual(st.st_mtime, st.st_mtime_ns / 1e9, delta=1e-3)
            self.assertIsInstance(st.st_atime, float)
            self.assertIsInstance(st.st_ctime_ns, int)
            self.assertEqual(os.path.getsize(self.path), 1234)

    def test_each_result_is_its_own(self):
        a = os.stat(self.path)
        for _ in range(N):
            b = os.stat(self.path)
            self.assertIsNot(a, b)
            self.assertEqual(a.st_ino, b.st_ino)
            self.assertEqual(a, b)
        with open(self.path, "ab") as f:
            f.write(b"y")
        self.assertEqual(os.stat(self.path).st_size, 1235)
        self.assertEqual(a.st_size, 1234)

    def test_same_as_lstat_and_fstat(self):
        for _ in range(N // 10):
            st = os.stat(self.path)
            with open(self.path, "rb") as f:
                fst = os.fstat(f.fileno())
            self.assertEqual(st.st_ino, fst.st_ino)
            self.assertEqual(st.st_size, fst.st_size)
            self.assertEqual(os.lstat(self.path).st_mode, st.st_mode)

    def test_reduce(self):
        st = os.stat(self.path)
        cls, args = st.__reduce__()[:2]
        self.assertEqual(cls(*args), st)


class PartialReadClose(unittest.TestCase):
    def setUp(self):
        fd, self.path = tempfile.mkstemp()
        self.data = bytes(range(256)) * 64
        os.write(fd, self.data)
        os.close(fd)

    def tearDown(self):
        os.unlink(self.path)

    def test_binary(self):
        for _ in range(N):
            with open(self.path, "rb") as f:
                self.assertEqual(f.read(16), self.data[:16])
            self.assertTrue(f.closed)
            with self.assertRaises(ValueError):
                f.read(1)
        with open(self.path, "rb") as f:
            self.assertEqual(f.read(), self.data)

    def test_text_line_then_close(self):
        with open(self.path, "w") as f:
            f.write("first\nsecond\n" * 500)
        for _ in range(N):
            with open(self.path) as f:
                self.assertEqual(f.readline(), "first\n")
        with open(self.path) as f:
            self.assertEqual(len(f.read()), 13 * 500)

    def test_fileio_reinit(self):
        f = open(self.path, "rb", buffering=0)
        try:
            self.assertEqual(f.read(4), self.data[:4])
        finally:
            f.close()
        self.assertTrue(f.closed)


if __name__ == "__main__":
    unittest.main()
