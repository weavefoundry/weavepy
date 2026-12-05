"""Streams going away, in hot loops.

An in-memory stream with nothing staged skips the destructor's flush and
descriptor work; a file stream still flushes what it staged and closes
its descriptor, and its `.buffer` sibling's staged bytes still reach the
file first. Weak references to either kind still clear and call back.
Names and modes still read back as given.
"""

import gc
import io
import os
import tempfile
import unittest
import weakref


class StreamReleasePaths(unittest.TestCase):
    def test_bytesio_loop(self):
        for i in range(5000):
            b = io.BytesIO()
            b.write(b"abc")
            b.write(bytes([i % 256]))
            self.assertEqual(b.getvalue(), b"abc" + bytes([i % 256]))
        b = io.BytesIO(b"seed")
        self.assertEqual(b.read(), b"seed")

    def test_stringio_loop(self):
        for i in range(5000):
            s = io.StringIO()
            s.write("x" * (i % 5))
            self.assertEqual(s.getvalue(), "x" * (i % 5))

    def test_weakref_callbacks(self):
        seen = []
        for i in range(500):
            b = io.BytesIO(b"x")
            s = io.StringIO("y")
            r1 = weakref.ref(b, lambda _r, i=i: seen.append(("b", i)))
            r2 = weakref.ref(s, lambda _r, i=i: seen.append(("s", i)))
            del b, s
            gc.collect()
            self.assertIsNone(r1())
            self.assertIsNone(r2())
        self.assertEqual(len(seen), 1000)

    def test_unclosed_file_flushes(self):
        with tempfile.TemporaryDirectory() as d:
            for i in range(200):
                path = os.path.join(d, f"f{i % 3}.txt")
                f = open(path, "w")
                f.write("line %d\n" % i)
                del f
                gc.collect()
                with open(path) as g:
                    self.assertEqual(g.read(), "line %d\n" % i)

    def test_unclosed_buffer_sibling_flushes(self):
        with tempfile.TemporaryDirectory() as d:
            path = os.path.join(d, "sib.bin")
            f = open(path, "w", encoding="ascii")
            f.buffer.write(b"raw-")
            f.write("text")
            del f
            gc.collect()
            with open(path, "rb") as g:
                self.assertEqual(g.read(), b"raw-text")

    def test_names_and_modes(self):
        with tempfile.TemporaryDirectory() as d:
            path = os.path.join(d, "n.txt")
            with open(path, "w") as f:
                self.assertEqual(f.name, path)
                self.assertEqual(f.mode, "w")
                self.assertEqual(f.buffer.name, path)
                self.assertEqual(f.buffer.mode, "wb")
            with open(path, "rb") as f:
                self.assertEqual(f.mode, "rb")
            fd = os.open(path, os.O_RDONLY)
            with os.fdopen(fd, "r") as f:
                self.assertEqual(f.name, fd)
                self.assertEqual(f.mode, "r")
            with open(os.fsencode(path), "r") as f:
                self.assertEqual(f.name, os.fsencode(path))
        self.assertFalse(hasattr(io.BytesIO(), "name"))
        self.assertFalse(hasattr(io.StringIO(), "mode"))


if __name__ == "__main__":
    unittest.main()
