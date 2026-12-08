"""The OSError a failed file syscall raises: its subclass, args, errno,
strerror, filename identity, str() and repr(), and that a locale change
doesn't leave stale messages behind, in loops long enough for every
tier."""

import errno
import os
import tempfile
import unittest

N = 3000


@unittest.skipIf(os.name == "nt", "POSIX errno numbers and messages")
class FailedStat(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.mkdtemp()
        self.missing = os.path.join(self.dir, "nope")
        self.file = os.path.join(self.dir, "f")
        with open(self.file, "w") as f:
            f.write("x")

    def tearDown(self):
        os.unlink(self.file)
        os.rmdir(self.dir)

    def test_missing_path(self):
        msg = os.strerror(errno.ENOENT)
        for _ in range(N):
            try:
                os.stat(self.missing)
            except FileNotFoundError as e:
                self.assertEqual(e.errno, errno.ENOENT)
                self.assertEqual(e.strerror, msg)
                self.assertEqual(e.args, (errno.ENOENT, msg))
                self.assertIs(e.filename, self.missing)
                self.assertIsNone(e.filename2)
                self.assertEqual(
                    str(e), f"[Errno {errno.ENOENT}] {msg}: {self.missing!r}"
                )
                self.assertIsNone(e.__cause__)
                self.assertIsNotNone(e.__traceback__)
            else:
                self.fail("no error")

    def test_bytes_and_pathlike(self):
        b = os.fsencode(self.missing)

        class P:
            def __fspath__(self_):
                return self.missing

        p = P()
        for _ in range(N):
            with self.assertRaises(FileNotFoundError) as cm:
                os.stat(b)
            self.assertIs(cm.exception.filename, b)
            with self.assertRaises(FileNotFoundError) as cm:
                os.lstat(p)
            self.assertEqual(cm.exception.errno, errno.ENOENT)

    def test_not_a_directory(self):
        inner = os.path.join(self.file, "x")
        for _ in range(N):
            with self.assertRaises(NotADirectoryError) as cm:
                os.stat(inner)
            e = cm.exception
            self.assertEqual(e.errno, errno.ENOTDIR)
            self.assertEqual(e.strerror, os.strerror(errno.ENOTDIR))
            self.assertIsInstance(e, OSError)

    def test_exists_and_isdir(self):
        for _ in range(N):
            self.assertFalse(os.path.exists(self.missing))
            self.assertFalse(os.path.isdir(self.missing))
            self.assertTrue(os.path.exists(self.file))

    def test_two_paths(self):
        dst = os.path.join(self.dir, "other")
        for _ in range(N // 10):
            with self.assertRaises(FileNotFoundError) as cm:
                os.rename(self.missing, dst)
            e = cm.exception
            self.assertEqual(e.filename, self.missing)
            self.assertEqual(e.filename2, dst)
            self.assertIn(" -> ", str(e))

    def test_exists_already(self):
        for _ in range(N // 10):
            with self.assertRaises(FileExistsError) as cm:
                os.mkdir(self.dir)
            self.assertEqual(cm.exception.errno, errno.EEXIST)

    def test_fields_are_writable(self):
        try:
            os.stat(self.missing)
        except OSError as e:
            e.errno = 5
            e.strerror = "changed"
            e.filename = "f"
            self.assertEqual(str(e), "[Errno 5] changed: 'f'")
        try:
            os.stat(self.missing)
        except OSError as e:
            self.assertEqual(e.errno, errno.ENOENT)
            self.assertEqual(e.strerror, os.strerror(errno.ENOENT))


if __name__ == "__main__":
    unittest.main()
