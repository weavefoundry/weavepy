"""Iterating a text file by line where lines are plain ASCII, mixed with
non-ASCII ones, end in `\\r\\n` or `\\r`, or use each `newline` mode and
codec: the lines, their lengths, `f.newlines`, and reads and tells after
a partial iteration, in loops long enough for every tier."""

import os
import tempfile
import unittest

N = 300


class TextLines(unittest.TestCase):
    def setUp(self):
        fd, self.path = tempfile.mkstemp()
        os.close(fd)

    def tearDown(self):
        os.unlink(self.path)

    def write(self, data):
        with open(self.path, "wb") as f:
            f.write(data)

    def lines(self, **kw):
        with open(self.path, **kw) as f:
            return [line for line in f], f.newlines

    def test_plain(self):
        self.write(b"some line of text\n" * 1000 + b"tail")
        for _ in range(N):
            lines, nl = self.lines()
            self.assertEqual(len(lines), 1001)
            self.assertEqual(lines[0], "some line of text\n")
            self.assertEqual(lines[-1], "tail")
            self.assertEqual(sum(len(x) for x in lines), 18 * 1000 + 4)
            self.assertEqual(nl, "\n")

    def test_mixed_non_ascii(self):
        text = "abc\n" * 300 + "café ☕\n" + "def\n" * 300 + "naïve\n" + "x\n"
        self.write(text.encode())
        for _ in range(N):
            lines, _ = self.lines(encoding="utf-8")
            self.assertEqual("".join(lines), text)
            self.assertEqual(lines[300], "café ☕\n")
            self.assertEqual(len(lines[300]), 7)
            self.assertEqual(lines[301], "def\n")

    def test_latin1_and_ascii(self):
        self.write(b"plain\n" * 200 + b"caf\xe9\n" + b"end\n")
        for _ in range(N):
            lines, _ = self.lines(encoding="latin-1")
            self.assertEqual(lines[200], "caf\xe9\n")
            self.assertEqual(lines[-1], "end\n")
            lines, _ = self.lines(encoding="ascii", errors="replace")
            self.assertEqual(lines[200], "caf�\n")
        with self.assertRaises(UnicodeDecodeError):
            self.lines(encoding="ascii")

    def test_crlf_universal(self):
        self.write(b"one\r\n" * 200 + b"two\n" + b"three\r" + b"four")
        for _ in range(N):
            lines, nl = self.lines()
            self.assertEqual(lines[0], "one\n")
            self.assertEqual(lines[200], "two\n")
            self.assertEqual(lines[201], "three\n")
            self.assertEqual(lines[202], "four")
            self.assertEqual(nl, ("\r", "\n", "\r\n"))

    def test_newline_modes(self):
        self.write(b"a\r\nb\rc\nd" * 100)
        for _ in range(N // 10):
            lines, _ = self.lines(newline="")
            self.assertEqual(lines[:4], ["a\r\n", "b\r", "c\n", "da\r\n"])
            lines, _ = self.lines(newline="\n")
            self.assertEqual(lines[0], "a\r\n")
            self.assertEqual(lines[1], "b\rc\n")
            lines, _ = self.lines(newline="\r")
            self.assertEqual(lines[:2], ["a\r", "\nb\r"])

    def test_partial_then_read_and_tell(self):
        self.write(b"line\n" * 500)
        for _ in range(N):
            with open(self.path) as f:
                self.assertEqual(next(f), "line\n")
                self.assertEqual(f.readline(), "line\n")
                self.assertEqual(len(f.read()), 5 * 498)
            with open(self.path) as f:
                self.assertEqual(f.readline(), "line\n")
                self.assertEqual(f.tell(), 5)
                f.seek(0)
                self.assertEqual(len(list(f)), 500)

    def test_short_lines(self):
        self.write(b"\n" * 300 + b"a\n" * 300 + b"ab")
        for _ in range(N):
            lines, _ = self.lines()
            self.assertEqual(lines[0], "\n")
            self.assertEqual(lines[300], "a\n")
            self.assertEqual(lines[-1], "ab")
            self.assertEqual(len(lines), 601)

    def test_binary_lines(self):
        self.write(b"x\r\n" * 100 + b"\xff\n")
        for _ in range(N):
            with open(self.path, "rb") as f:
                lines = list(f)
            self.assertEqual(lines[0], b"x\r\n")
            self.assertEqual(lines[-1], b"\xff\n")


if __name__ == "__main__":
    unittest.main()
