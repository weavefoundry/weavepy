"""Text and buffered streams, line by line and write by write.

A line already at hand and a write with room are taken without the stream's
general path: what they return, what they leave behind, and every state that
must keep them off (a closed stream, a `\\r`, a chunk's end, another
encoding, a size, a subclass) are checked here against plain text.
"""

import io
import os
import socket
import subprocess
import sys
import threading
import unittest


class Raw(io.RawIOBase):
    """A raw stream in Python over some bytes, `step` at a time."""

    def __init__(self, data=b"", step=7):
        self.data = data
        self.at = 0
        self.step = step
        self.out = []

    def readable(self):
        return True

    def writable(self):
        return True

    def readinto(self, b):
        n = min(len(b), self.step, len(self.data) - self.at)
        b[:n] = self.data[self.at : self.at + n]
        self.at += n
        return n

    def write(self, b):
        self.out.append(bytes(b))
        return len(b)


TEXTS = (
    "",
    "one",
    "one\n",
    "one\ntwo\nthree",
    "\n\n\n",
    "a\r\nb\rc\nd\r",
    "caf\u00e9\n\u4e16\u754c\n\U0001f600 end\n",
    "x" * 9000 + "\n" + "y" * 20000 + "\nz\n",
    "".join("line %d\n" % i for i in range(3000)),
)


def expected(text, newline):
    if newline is None:
        text = text.replace("\r\n", "\n").replace("\r", "\n")
    if newline in (None, "\n"):
        parts = text.split("\n")
        lines = [p + "\n" for p in parts[:-1]] + parts[-1:]
    elif newline == "":
        return [x for x in text.splitlines(True)]
    else:
        parts = text.split(newline)
        lines = [p + newline for p in parts[:-1]] + parts[-1:]
    return [x for x in lines if x]


class TextReadTest(unittest.TestCase):
    def buffers(self, data):
        yield io.BytesIO(data)
        yield io.BufferedReader(io.BytesIO(data))
        yield io.BufferedReader(Raw(data))
        yield io.BufferedReader(Raw(data, 5000))

    def test_lines(self):
        for text in TEXTS:
            data = text.encode()
            for newline in None, "", "\n", "\r", "\r\n":
                want = expected(text, newline)
                for b in self.buffers(data):
                    t = io.TextIOWrapper(b, "utf-8", newline=newline)
                    self.assertEqual([x for x in t], want)
                    self.assertEqual(t.readline(), "")
                for b in self.buffers(data):
                    t = io.TextIOWrapper(b, "utf-8", newline=newline)
                    out = []
                    while line := t.readline():
                        out.append(line)
                    self.assertEqual(out, want)
                for b in self.buffers(data):
                    t = io.TextIOWrapper(b, "utf-8", newline=newline)
                    self.assertEqual(t.read(), "".join(want))
                    self.assertEqual(t.read(), "")

    def test_mixed_reads(self):
        text = "".join("line %d\n" % i for i in range(400))
        for b in self.buffers(text.encode()):
            t = io.TextIOWrapper(b, "utf-8")
            out = []
            for i in range(60):
                out.append(t.readline())
                out.append(t.read(3))
                out.append(t.readline())
            out.append(t.read())
            self.assertEqual("".join(out), text)

    def test_readline_size(self):
        text = "abc\r\nd\u00e9f\rgh\n\r\n\u4e16\u754c" * 40
        for newline in None, "", "\n", "\r", "\r\n":
            for size in 1, 2, 3, 4, 5, 100:
                # (Each search for a line's end starts afresh after a cut.)
                want = []
                rest = text
                if newline is None:
                    rest = "".join(expected(text, None))
                while rest:
                    want.append(expected(rest, newline)[0][:size])
                    rest = rest[len(want[-1]) :]
                for b in self.buffers(text.encode()):
                    t = io.TextIOWrapper(b, "utf-8", newline=newline)
                    self.assertEqual(t.readline(0), "")
                    out = []
                    while line := t.readline(size):
                        out.append(line)
                    self.assertEqual(out, want, (newline, size))

    def test_newlines_seen(self):
        t = io.TextIOWrapper(io.BytesIO(b"a\nb\nc\r\nd\re\n"), "utf-8")
        seen = []
        for line in t:
            seen.append((line, t.newlines))
        self.assertEqual([x for x, _ in seen], ["a\n", "b\n", "c\n", "d\n", "e\n"])
        self.assertEqual(seen[-1][1], ("\r", "\n", "\r\n"))
        t = io.TextIOWrapper(io.BytesIO(b"a\nb\n"), "utf-8", newline="\n")
        self.assertEqual(list(t), ["a\n", "b\n"])
        self.assertIsNone(t.newlines)

    def test_encodings(self):
        text = "na\u00efve\ncaf\u00e9\n" * 50
        for enc in "latin-1", "utf-16", "utf-8-sig", "cp1252":
            t = io.TextIOWrapper(io.BytesIO(text.encode(enc)), enc)
            self.assertEqual(list(t), text.splitlines(True))
        t = io.TextIOWrapper(io.BytesIO(b"a\xff\nb\n"), "utf-8", errors="surrogateescape")
        self.assertEqual(list(t), ["a\udcff\n", "b\n"])

    def test_closed(self):
        for b in self.buffers(b"a\nb\nc\nd\n"):
            t = io.TextIOWrapper(b, "utf-8")
            self.assertEqual(t.readline(), "a\n")
            self.assertEqual(t.readline(), "b\n")
            t.close()
            self.assertRaises(ValueError, t.readline)
            self.assertRaises(ValueError, next, t)
            self.assertRaises(ValueError, t.read)
        b = io.BytesIO(b"a\nb\nc\nd\n")
        t = io.TextIOWrapper(b, "utf-8")
        self.assertEqual([t.readline(), t.readline()], ["a\n", "b\n"])
        b.close()
        self.assertRaises(ValueError, t.readline)

    def test_detached(self):
        t = io.TextIOWrapper(io.BytesIO(b"a\nb\nc\n"), "utf-8")
        self.assertEqual([t.readline(), t.readline()], ["a\n", "b\n"])
        t.detach()
        self.assertRaises(ValueError, t.readline)

    def test_tell(self):
        text = "caf\u00e9\nab\n\u4e16\u754c\nend\n"
        t = io.TextIOWrapper(io.BytesIO(text.encode()), "utf-8")
        at = 0
        cookies = []
        while line := t.readline():
            at += len(line.encode())
            cookies.append((t.tell(), at))
        for cookie, want in cookies:
            self.assertEqual(cookie, want)
        t.seek(cookies[1][0])
        self.assertEqual(t.readline(), "\u4e16\u754c\n")

    def test_write_after_read(self):
        b = io.BytesIO(b"one\ntwo\nthree\n")
        t = io.TextIOWrapper(b, "utf-8")
        self.assertEqual(t.readline(), "one\n")
        self.assertEqual(t.readline(), "two\n")
        t.seek(t.tell())
        t.write("THREE")
        t.flush()
        self.assertEqual(b.getvalue(), b"one\ntwo\nTHREE\n")

    def test_iterate_in_loops(self):
        data = b"".join(b"%d\n" % i for i in range(50))
        for _ in range(300):
            total = 0
            for line in io.TextIOWrapper(io.BytesIO(data), "utf-8"):
                total += int(line)
            for i, line in enumerate(io.BufferedReader(io.BytesIO(data))):
                total += int(line) - i
            self.assertEqual(total, 1225)


class TextWriteTest(unittest.TestCase):
    def test_writes(self):
        parts = ["a", "line\n", "caf\u00e9", "", "x" * 5000, "\r\n", "\U0001f600\n"] * 40
        for enc in "utf-8", "UTF-8", "utf-16", "utf-8-sig":
            for newline in None, "", "\n", "\r", "\r\n":
                b = io.BytesIO()
                t = io.TextIOWrapper(b, enc, newline=newline)
                for p in parts:
                    self.assertEqual(t.write(p), len(p))
                t.flush()
                nl = {None: os.linesep, "": "\n"}.get(newline, newline)
                want = "".join(parts).replace("\n", nl).encode(enc)
                self.assertEqual(b.getvalue(), want)

    def test_unencodable(self):
        t = io.TextIOWrapper(io.BytesIO(), "ascii")
        for _ in range(50):
            t.write("plain")
            self.assertRaises(UnicodeEncodeError, t.write, "caf\u00e9")
        t.flush()
        self.assertEqual(t.buffer.getvalue(), b"plain" * 50)

    def test_chunks(self):
        raw = Raw()
        t = io.TextIOWrapper(io.BufferedWriter(raw, 10), "utf-8")
        for _ in range(3000):
            t.write("0123456789")
        t.flush()
        self.assertEqual(b"".join(raw.out), b"0123456789" * 3000)

    def test_pending_until_flushed(self):
        b = io.BytesIO()
        t = io.TextIOWrapper(b, "utf-8")
        for _ in range(20):
            t.write("abc\n")
        self.assertEqual(b.getvalue(), b"")
        t.flush()
        self.assertEqual(b.getvalue(), b"abc\n" * 20)

    def test_line_buffering(self):
        b = io.BytesIO()
        t = io.TextIOWrapper(b, "utf-8", newline="\n", line_buffering=True)
        for i in range(1, 30):
            t.write("abc")
            self.assertEqual(len(b.getvalue()), 7 * (i - 1))
            t.write("def\n")
            self.assertEqual(len(b.getvalue()), 7 * i)
        t = io.TextIOWrapper(b := io.BytesIO(), "utf-8", write_through=True)
        for i in range(1, 30):
            t.write("abc")
            self.assertEqual(len(b.getvalue()), 3 * i)

    def test_closed(self):
        t = io.TextIOWrapper(io.BytesIO(), "utf-8")
        for _ in range(20):
            t.write("a")
        t.close()
        self.assertRaises(ValueError, t.write, "a")
        b = io.BytesIO()
        t = io.TextIOWrapper(b, "utf-8")
        for _ in range(20):
            t.write("a")
        b.close()
        self.assertRaises(ValueError, t.write, "a")


class BufferedTest(unittest.TestCase):
    def test_lines(self):
        for text in TEXTS:
            data = text.encode()
            want = data.split(b"\n")
            want = [x + b"\n" for x in want[:-1]] + [x for x in want[-1:] if x]
            for raw in io.BytesIO(data), Raw(data), Raw(data, 4096):
                self.assertEqual([x for x in io.BufferedReader(raw)], want)
            r = io.BufferedReader(Raw(data, 100), 16)
            out = []
            while line := r.readline():
                out.append(line)
            self.assertEqual(out, want)

    def test_mixed(self):
        data = b"".join(b"line %d\n" % i for i in range(300))
        r = io.BufferedReader(Raw(data, 50))
        out = []
        for _ in range(50):
            out += [r.readline(), r.read(3), r.readline(4), r.peek(1)[:0], next(r)]
        out.append(r.read())
        self.assertEqual(b"".join(out), data)

    def test_closed(self):
        for raw in io.BytesIO(b"a\nb\nc\n"), Raw(b"a\nb\nc\n"):
            r = io.BufferedReader(raw)
            self.assertEqual([r.readline(), r.readline()], [b"a\n", b"b\n"])
            r.close()
            self.assertRaises(ValueError, r.readline)
            self.assertRaises(ValueError, next, r)

    def test_write(self):
        for size in 1, 10, 64, 8192:
            raw = Raw()
            w = io.BufferedWriter(raw, size)
            for i in range(500):
                self.assertEqual(w.write(b"%d," % i), len(b"%d," % i))
            w.write(bytearray(b"end"))
            w.flush()
            self.assertEqual(
                b"".join(raw.out), b"".join(b"%d," % i for i in range(500)) + b"end"
            )
            self.assertRaises(TypeError, w.write, "text")
            w.close()
            self.assertRaises(ValueError, w.write, b"a")

    def test_subclass(self):
        class Loud(io.BufferedReader):
            def readline(self, size=-1):
                return super().readline(size).upper()

        r = Loud(io.BytesIO(b"a\nb\nc\n"))
        self.assertEqual([r.readline(), r.readline()], [b"A\n", b"B\n"])


class StreamingTest(unittest.TestCase):
    """Streams that can't seek, decoded chunk by chunk."""

    def socket_file(self, data, *args, **kwargs):
        a, b = socket.socketpair()

        def send():
            with a:
                a.sendall(data)

        t = threading.Thread(target=send)
        t.start()
        self.addCleanup(b.close)
        self.addCleanup(t.join)
        return b.makefile(*args, **kwargs)

    def test_socket(self):
        for text in TEXTS:
            for newline in None, "", "\n":
                want = expected(text, newline)
                with self.socket_file(
                    text.encode(), "r", encoding="utf-8", newline=newline
                ) as f:
                    self.assertEqual([x for x in f], want)
                with self.socket_file(
                    text.encode(), "r", encoding="utf-8", newline=newline
                ) as f:
                    self.assertEqual(f.read(), "".join(want))
            with self.socket_file(text.encode(), "rb") as f:
                self.assertEqual(b"".join(f), text.encode())

    def test_split_characters(self):
        text = "\u4e16\U0001f600\u00e9" * 5000 + "\n" + "\u754c" * 9001
        with self.socket_file(text.encode(), "r", encoding="utf-8") as f:
            self.assertEqual(f.read(4), text[:4])
            self.assertEqual(f.readline() + f.readline(), text[4:])

    def test_pipe(self):
        code = "for i in range(20000): print('line', i)"
        want = ["line %d\n" % i for i in range(20000)]
        cmd = [sys.executable, "-c", code]
        with subprocess.Popen(cmd, stdout=subprocess.PIPE, text=True) as p:
            self.assertEqual([x for x in p.stdout], want)
        r = subprocess.run(cmd, stdout=subprocess.PIPE, text=True)
        self.assertEqual(r.stdout, "".join(want))


if __name__ == "__main__":
    unittest.main()
