"""The platform's `os.O_*` open flags, `os.read`, and `tempfile` files.

CPython lists every open flag its platform defines. `tempfile` reads
`os.O_TMPFILE` to open an anonymous file on Linux; without it,
`TemporaryFile` made a named file and unlinked it.
"""

import os
import sys
import tempfile
import unittest

LINUX = ("O_ASYNC", "O_DSYNC", "O_FSYNC", "O_RSYNC", "O_LARGEFILE",
         "O_NOATIME", "O_PATH", "O_TMPFILE")
MACOS = ("O_ASYNC", "O_DSYNC", "O_FSYNC", "O_EXLOCK", "O_SHLOCK",
         "O_EVTONLY", "O_SYMLINK", "O_NOFOLLOW_ANY", "O_EXEC", "O_SEARCH")


class OpenFlagTests(unittest.TestCase):
    @unittest.skipUnless(sys.platform.startswith("linux"), "Linux flags")
    def test_linux_flags(self):
        for name in LINUX:
            self.assertIsInstance(getattr(os, name), int, name)
        # (O_TMPFILE carries O_DIRECTORY on every Linux architecture.)
        self.assertEqual(os.O_TMPFILE & os.O_DIRECTORY, os.O_DIRECTORY)
        self.assertEqual(os.O_FSYNC, os.O_SYNC)

    @unittest.skipUnless(sys.platform == "darwin", "macOS flags")
    def test_macos_flags(self):
        for name in MACOS:
            self.assertIsInstance(getattr(os, name), int, name)
        self.assertEqual(os.O_FSYNC, os.O_SYNC)

    def test_flags_are_ints(self):
        for name in dir(os):
            if name.startswith("O_"):
                self.assertIsInstance(getattr(os, name), int, name)


class ReadTests(unittest.TestCase):
    def test_read_returns_what_was_written(self):
        r, w = os.pipe()
        try:
            for i in range(300):
                data = bytes(range(i % 50))
                if data:
                    os.write(w, data)
                    self.assertEqual(os.read(r, 50000), data)
            os.write(w, b"abcdef")
            self.assertEqual(os.read(r, 2), b"ab")
            self.assertEqual(os.read(r, 1), b"c")
            self.assertEqual(os.read(r, 0), b"")
            self.assertEqual(os.read(r, 50000), b"def")
        finally:
            os.close(w)
        try:
            self.assertEqual(os.read(r, 50000), b"")
        finally:
            os.close(r)


class TempfileTests(unittest.TestCase):
    def test_temporary_file_round_trip(self):
        for _ in range(200):
            with tempfile.TemporaryFile() as f:
                self.assertEqual(f.write(b"hello"), 5)
                f.seek(0)
                self.assertEqual(f.read(), b"hello")
                self.assertEqual(f.mode, "rb+")

    def test_temporary_text_file(self):
        with tempfile.TemporaryFile("w+", encoding="ascii") as f:
            f.write("abc\n")
            f.seek(0)
            self.assertEqual(f.read(), "abc\n")

    @unittest.skipUnless(sys.platform.startswith("linux"), "anonymous files")
    def test_temporary_file_is_anonymous(self):
        # (A directory of its own: tests running alongside make and
        # remove files in the shared one.)
        with tempfile.TemporaryDirectory() as d:
            with tempfile.TemporaryFile(dir=d) as f:
                self.assertIsInstance(f.name, int)
                self.assertEqual(os.listdir(d), [])

    def test_named_temporary_file(self):
        for _ in range(100):
            with tempfile.NamedTemporaryFile("w", encoding="ascii") as f:
                f.write("hello")
                f.flush()
                name = f.name
                self.assertTrue(os.path.exists(name))
                with open(name, encoding="ascii") as g:
                    self.assertEqual(g.read(), "hello")
            self.assertFalse(os.path.exists(name))


if __name__ == "__main__":
    unittest.main()
