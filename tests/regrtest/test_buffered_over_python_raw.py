"""Buffered streams over a raw stream written in Python (a socket's file
objects, any RawIOBase subclass): the read-ahead and the pending writes are
kept in place between calls. Every read and write form must give the bytes
and the raw calls the general path gives, warm and cold."""

import io
import socket
import unittest

N = 300


class ChunkRaw(io.RawIOBase):
    """Hands out `data` in pieces of at most `step` bytes."""

    def __init__(self, data, step=7):
        self.data = data
        self.pos = 0
        self.step = step
        self.calls = 0
        self.sizes = []

    def readable(self):
        return True

    def readinto(self, b):
        self.calls += 1
        self.sizes.append(len(b))
        n = min(len(b), self.step, len(self.data) - self.pos)
        b[:n] = self.data[self.pos:self.pos + n]
        self.pos += n
        return n


class SinkRaw(io.RawIOBase):
    def __init__(self, limit=None):
        self.chunks = []
        self.limit = limit

    def writable(self):
        return True

    def write(self, b):
        b = bytes(b)
        if self.limit is not None:
            b = b[:self.limit]
        self.chunks.append(b)
        return len(b)

    def value(self):
        return b"".join(self.chunks)


class TestReads(unittest.TestCase):
    def test_readline_many(self):
        data = b"".join(b"line %d\n" % i for i in range(N))
        f = io.BufferedReader(ChunkRaw(data))
        for i in range(N):
            self.assertEqual(f.readline(), b"line %d\n" % i)
        self.assertEqual(f.readline(), b"")
        self.assertEqual(f.readline(), b"")

    def test_readline_limit(self):
        data = b"abcdefghij\n" * N
        f = io.BufferedReader(ChunkRaw(data, 5))
        out = []
        for i in range(N * 4):
            piece = f.readline(4)
            if not piece:
                break
            self.assertLessEqual(len(piece), 4)
            out.append(piece)
        self.assertEqual(b"".join(out), data)

    def test_readline_no_final_newline(self):
        f = io.BufferedReader(ChunkRaw(b"one\ntwo", 2))
        self.assertEqual(f.readline(), b"one\n")
        self.assertEqual(f.readline(), b"two")
        self.assertEqual(f.readline(), b"")

    def test_read_sizes(self):
        data = bytes(range(256)) * 20
        for step in (1, 3, 64, 5000):
            f = io.BufferedReader(ChunkRaw(data, step), buffer_size=64)
            got = bytearray()
            i = 0
            while True:
                piece = f.read(1 + i % 13)
                if not piece:
                    break
                got += piece
                i += 1
            self.assertEqual(bytes(got), data)

    def test_read_all(self):
        data = b"xyz" * 1000
        f = io.BufferedReader(ChunkRaw(data, 100))
        self.assertEqual(f.read(5), b"xyzxy")
        self.assertEqual(f.read(), data[5:])
        self.assertEqual(f.read(), b"")
        self.assertEqual(f.read(3), b"")

    def test_read1_and_peek(self):
        data = b"0123456789" * 30
        f = io.BufferedReader(ChunkRaw(data, 10), buffer_size=16)
        got = bytearray()
        for i in range(N):
            ahead = f.peek(1)
            if not ahead:
                break
            self.assertEqual(data[len(got):len(got) + len(ahead)], ahead)
            piece = f.read1(4)
            self.assertTrue(0 < len(piece) <= 4)
            got += piece
        self.assertEqual(bytes(got), data)

    def test_readinto(self):
        data = bytes(range(200)) * 5
        f = io.BufferedReader(ChunkRaw(data, 9), buffer_size=32)
        got = bytearray()
        buf = bytearray(11)
        while True:
            n = f.readinto(buf)
            if not n:
                break
            got += buf[:n]
        self.assertEqual(bytes(got), data)

    def test_readinto1(self):
        data = b"abcdefg" * 100
        f = io.BufferedReader(ChunkRaw(data, 5), buffer_size=20)
        got = bytearray()
        buf = bytearray(6)
        while True:
            n = f.readinto1(buf)
            if not n:
                break
            got += buf[:n]
        self.assertEqual(bytes(got), data)

    def test_mixed_forms(self):
        data = b"".join(b"row %03d\n" % i for i in range(200))
        f = io.BufferedReader(ChunkRaw(data, 13), buffer_size=40)
        got = bytearray()
        buf = bytearray(5)
        i = 0
        while len(got) < len(data):
            k = i % 5
            if k == 0:
                got += f.readline()
            elif k == 1:
                got += f.read(3)
            elif k == 2:
                n = f.readinto(buf)
                got += buf[:n]
            elif k == 3:
                got += f.read1(7)
            else:
                f.peek(2)
            i += 1
        self.assertEqual(bytes(got), data)
        self.assertEqual(f.read(), b"")

    def test_iteration(self):
        data = b"".join(b"%d\n" % i for i in range(N))
        f = io.BufferedReader(ChunkRaw(data, 11))
        seen = []
        for line in f:
            seen.append(line)
        self.assertEqual(seen, [b"%d\n" % i for i in range(N)])
        self.assertEqual(list(f), [])

    def test_iteration_break_and_resume(self):
        data = b"".join(b"%d\n" % i for i in range(N))
        f = io.BufferedReader(ChunkRaw(data, 11))
        for line in f:
            if line == b"9\n":
                break
        self.assertEqual(f.readline(), b"10\n")
        rest = [line for line in f]
        self.assertEqual(len(rest), N - 11)
        self.assertEqual(rest[-1], b"%d\n" % (N - 1))

    def test_readlines(self):
        data = b"a\nbb\nccc\n" * 50
        f = io.BufferedReader(ChunkRaw(data, 4))
        self.assertEqual(f.readlines(), [b"a\n", b"bb\n", b"ccc\n"] * 50)

    def test_raw_asked_for_buffer_size(self):
        raw = ChunkRaw(b"x" * 1000, 1000)
        f = io.BufferedReader(raw, buffer_size=100)
        self.assertEqual(f.read(1), b"x")
        self.assertEqual(raw.sizes[0], 100)

    def test_empty_stream(self):
        f = io.BufferedReader(ChunkRaw(b""))
        self.assertEqual(f.readline(), b"")
        self.assertEqual(f.read(4), b"")
        self.assertEqual(f.peek(1), b"")
        self.assertEqual(list(f), [])

    def test_tell(self):
        data = b"0123456789" * 10

        class Seekable(ChunkRaw):
            def seekable(self):
                return True

            def seek(self, pos, whence=0):
                if whence == 0:
                    self.pos = pos
                elif whence == 1:
                    self.pos += pos
                else:
                    self.pos = len(self.data) + pos
                return self.pos

            def tell(self):
                return self.pos

        f = io.BufferedReader(Seekable(data, 30), buffer_size=30)
        self.assertEqual(f.read(4), b"0123")
        self.assertEqual(f.tell(), 4)
        self.assertEqual(f.readline(), data[4:])
        self.assertEqual(f.tell(), 100)
        f.seek(10)
        self.assertEqual(f.read(3), b"012")
        self.assertEqual(f.tell(), 13)
        f.seek(-2, 1)
        self.assertEqual(f.read(2), b"12")


class TestRawBehaviors(unittest.TestCase):
    def test_raw_keeps_the_buffer(self):
        # A raw stream that holds on to what it was handed still gets
        # the stream's bytes right at every later read.
        class Keeper(ChunkRaw):
            kept = None

            def readinto(self, b):
                n = super().readinto(b)
                if self.kept is None:
                    self.kept = b
                return n

        data = b"".join(b"%04d\n" % i for i in range(N))
        f = io.BufferedReader(Keeper(data, 10), buffer_size=20)
        self.assertEqual(f.read(), data)

    def test_raw_returns_none(self):
        class Later(io.RawIOBase):
            def __init__(self):
                self.turn = 0

            def readable(self):
                return True

            def readinto(self, b):
                self.turn += 1
                if self.turn % 2:
                    return None
                b[:3] = b"ab\n"
                return 3

        f = io.BufferedReader(Later())
        self.assertIsNone(f.read(3))
        self.assertEqual(f.read(3), b"ab\n")

    def test_raw_raises(self):
        class Boom(ChunkRaw):
            def readinto(self, b):
                if self.calls == 3:
                    raise OSError(5, "gone")
                return super().readinto(b)

        data = b"0123456789" * 10
        f = io.BufferedReader(Boom(data, 10), buffer_size=10)
        self.assertEqual(f.read(10), data[:10])
        self.assertEqual(f.read(10), data[:10])
        self.assertEqual(f.read(10), data[:10])
        with self.assertRaises(OSError) as cm:
            f.read(10)
        self.assertEqual(cm.exception.errno, 5)

    def test_raw_raises_in_loop(self):
        class Boom(ChunkRaw):
            def readinto(self, b):
                if self.calls == 20:
                    raise KeyError("stop here")
                return super().readinto(b)

        data = b"".join(b"%d\n" % i for i in range(N))
        f = io.BufferedReader(Boom(data, 8), buffer_size=8)
        seen = 0
        with self.assertRaises(KeyError):
            for line in f:
                seen += 1
        self.assertTrue(0 < seen < N)

    def test_raw_bad_count(self):
        class Liar(io.RawIOBase):
            def readable(self):
                return True

            def readinto(self, b):
                return len(b) + 1

        f = io.BufferedReader(Liar(), buffer_size=16)
        with self.assertRaises(OSError):
            f.read(4)

    def test_raw_bad_type(self):
        class Odd(io.RawIOBase):
            def readable(self):
                return True

            def readinto(self, b):
                return "three"

        f = io.BufferedReader(Odd())
        with self.assertRaises((TypeError, OSError)):
            f.read(4)

    def test_closed_raw(self):
        # (Each fill brings one line: nothing is left read ahead when
        # the raw stream closes.)
        raw = ChunkRaw(b"abc\n" * 10, 4)
        f = io.BufferedReader(raw)
        for i in range(5):
            self.assertEqual(f.readline(), b"abc\n")
            self.assertFalse(f.closed)
            self.assertFalse(raw.closed)
        raw.close()
        self.assertTrue(f.closed)
        self.assertRaises(ValueError, f.readline)
        self.assertRaises(ValueError, f.read, 1)
        self.assertRaises(ValueError, f.peek, 1)
        self.assertRaises(ValueError, f.read1, 1)
        self.assertRaises(ValueError, f.readinto, bytearray(2))

    def test_own_closed_property(self):
        class Flag(ChunkRaw):
            shut = False

            @property
            def closed(self):
                return self.shut

        raw = Flag(b"abc\n" * N, 4)
        f = io.BufferedReader(raw)
        for i in range(N // 2):
            self.assertEqual(f.readline(), b"abc\n")
            self.assertIs(f.closed, False)
        raw.shut = True
        self.assertIs(f.closed, True)
        self.assertRaises(ValueError, f.readline)
        raw.shut = False
        self.assertEqual(f.readline(), b"abc\n")

    def test_closed_value_passed_through(self):
        class Odd(ChunkRaw):
            @property
            def closed(self):
                return 0

        f = io.BufferedReader(Odd(b"abc\n"))
        self.assertEqual(f.closed, 0)
        self.assertEqual(f.readline(), b"abc\n")

    def test_detached(self):
        raw = ChunkRaw(b"abc\ndef\n")
        f = io.BufferedReader(raw)
        self.assertEqual(f.readline(), b"abc\n")
        self.assertIs(f.detach(), raw)
        self.assertRaises(ValueError, f.readline)
        self.assertRaises(ValueError, f.read, 1)

    def test_uninitialized(self):
        f = io.BufferedReader.__new__(io.BufferedReader)
        self.assertRaises(ValueError, f.readline)
        self.assertRaises(ValueError, f.read, 1)
        w = io.BufferedWriter.__new__(io.BufferedWriter)
        self.assertRaises(ValueError, w.write, b"x")

    def test_reinit(self):
        f = io.BufferedReader(ChunkRaw(b"first\nsecond\n"))
        self.assertEqual(f.readline(), b"first\n")
        f.__init__(ChunkRaw(b"other\n"))
        self.assertEqual(f.readline(), b"other\n")
        self.assertEqual(f.readline(), b"")


class TestWrites(unittest.TestCase):
    def test_small_writes_gather(self):
        raw = SinkRaw()
        f = io.BufferedWriter(raw, buffer_size=64)
        for i in range(N):
            self.assertEqual(f.write(b"ab"), 2)
        self.assertTrue(len(raw.chunks) < N)
        f.flush()
        self.assertEqual(raw.value(), b"ab" * N)

    def test_flush_each(self):
        raw = SinkRaw()
        f = io.BufferedWriter(raw)
        for i in range(N):
            f.write(b"%d," % i)
            f.flush()
        self.assertEqual(len(raw.chunks), N)
        self.assertEqual(raw.value(), b"".join(b"%d," % i for i in range(N)))

    def test_flush_with_nothing_pending(self):
        raw = SinkRaw()
        f = io.BufferedWriter(raw)
        for i in range(N):
            f.flush()
        self.assertEqual(raw.chunks, [])

    def test_large_write(self):
        raw = SinkRaw()
        f = io.BufferedWriter(raw, buffer_size=16)
        f.write(b"abc")
        f.write(b"x" * 1000)
        f.write(b"def")
        f.flush()
        self.assertEqual(raw.value(), b"abc" + b"x" * 1000 + b"def")

    def test_short_raw_writes(self):
        raw = SinkRaw(limit=3)
        f = io.BufferedWriter(raw, buffer_size=8)
        data = bytes(range(256))
        for i in range(0, 256, 5):
            f.write(data[i:i + 5])
        f.flush()
        self.assertEqual(raw.value(), data)
        self.assertTrue(all(len(c) <= 3 for c in raw.chunks))

    def test_write_kinds(self):
        raw = SinkRaw()
        f = io.BufferedWriter(raw)
        f.write(bytearray(b"ab"))
        f.write(memoryview(b"cd"))
        f.write(b"")
        self.assertRaises(TypeError, f.write, "text")
        f.flush()
        self.assertEqual(raw.value(), b"abcd")

    def test_write_after_close(self):
        raw = SinkRaw()
        f = io.BufferedWriter(raw)
        f.write(b"abc")
        f.close()
        self.assertEqual(raw.value(), b"abc")
        self.assertTrue(f.closed)
        self.assertRaises(ValueError, f.write, b"x")
        self.assertRaises(ValueError, f.flush)

    def test_raw_write_raises(self):
        class Boom(SinkRaw):
            def write(self, b):
                if len(self.chunks) == 2:
                    raise OSError(28, "full")
                return super().write(b)

        f = io.BufferedWriter(Boom())
        f.write(b"a")
        f.flush()
        f.write(b"b")
        f.flush()
        f.write(b"c")
        self.assertRaises(OSError, f.flush)

    def test_tell_counts_pending(self):
        class Seekable(SinkRaw):
            def seekable(self):
                return True

            def tell(self):
                return len(self.value())

            def seek(self, pos, whence=0):
                return self.tell()

        f = io.BufferedWriter(Seekable(), buffer_size=100)
        f.write(b"abc")
        self.assertEqual(f.tell(), 3)
        f.write(b"defg")
        self.assertEqual(f.tell(), 7)
        f.flush()
        self.assertEqual(f.tell(), 7)


class TestRandom(unittest.TestCase):
    def make(self, data):
        class Mem(io.RawIOBase):
            def __init__(self, data):
                self.buf = bytearray(data)
                self.pos = 0

            def readable(self):
                return True

            def writable(self):
                return True

            def seekable(self):
                return True

            def readinto(self, b):
                n = min(len(b), len(self.buf) - self.pos)
                b[:n] = self.buf[self.pos:self.pos + n]
                self.pos += n
                return n

            def write(self, b):
                b = bytes(b)
                self.buf[self.pos:self.pos + len(b)] = b
                self.pos += len(b)
                return len(b)

            def seek(self, pos, whence=0):
                if whence == 0:
                    self.pos = pos
                elif whence == 1:
                    self.pos += pos
                else:
                    self.pos = len(self.buf) + pos
                return self.pos

            def tell(self):
                return self.pos

        raw = Mem(data)
        return raw, io.BufferedRandom(raw, buffer_size=16)

    def test_read_then_write(self):
        raw, f = self.make(b"0123456789abcdefghij")
        self.assertEqual(f.read(3), b"012")
        f.write(b"XY")
        self.assertEqual(f.read(2), b"56")
        f.flush()
        self.assertEqual(bytes(raw.buf), b"012XY56789abcdefghij")

    def test_write_then_read(self):
        raw, f = self.make(b"0123456789")
        f.write(b"ab")
        self.assertEqual(f.read(3), b"234")
        f.seek(0)
        self.assertEqual(f.read(), b"ab23456789")

    def test_readline_after_write(self):
        raw, f = self.make(b"one\ntwo\nthree\n")
        self.assertEqual(f.readline(), b"one\n")
        f.write(b"TWO")
        self.assertEqual(f.readline(), b"\n")
        self.assertEqual(f.readline(), b"three\n")
        f.flush()
        self.assertEqual(bytes(raw.buf), b"one\nTWO\nthree\n")

    def test_many_turns(self):
        raw, f = self.make(b"." * 400)
        for i in range(100):
            f.seek(i * 4)
            self.assertEqual(f.read(2), b"..")
            f.write(b"%02d" % (i % 100))
        f.flush()
        self.assertEqual(bytes(raw.buf), b"".join(b"..%02d" % i for i in range(100)))


class TestSocketFiles(unittest.TestCase):
    def test_round_trips(self):
        a, b = socket.socketpair()
        try:
            rf = b.makefile("rb")
            wf = a.makefile("wb")
            for i in range(N):
                wf.write(b"hello %d\n" % i)
                wf.flush()
                self.assertEqual(rf.readline(), b"hello %d\n" % i)
            rf.close()
            wf.close()
        finally:
            a.close()
            b.close()

    def test_lines_to_the_end(self):
        a, b = socket.socketpair()
        try:
            rf = b.makefile("rb")
            data = b"".join(b"row %d\n" % i for i in range(N))
            a.sendall(data)
            a.shutdown(socket.SHUT_WR)
            lines = []
            for line in rf:
                lines.append(line)
            self.assertEqual(b"".join(lines), data)
            self.assertEqual(len(lines), N)
            self.assertEqual(rf.readline(), b"")
            rf.close()
        finally:
            a.close()
            b.close()

    def test_exact_reads(self):
        a, b = socket.socketpair()
        try:
            rf = b.makefile("rb")
            wf = a.makefile("wb")
            for i in range(N):
                body = b"x" * (i % 40)
                wf.write(b"%d\n" % len(body))
                wf.write(body)
                wf.flush()
                size = int(rf.readline())
                self.assertEqual(rf.read(size), body)
            rf.close()
            wf.close()
        finally:
            a.close()
            b.close()

    def test_closed_states(self):
        a, b = socket.socketpair()
        try:
            rf = b.makefile("rb")
            raw = rf.raw
            for i in range(N):
                self.assertIs(rf.closed, False)
                self.assertIs(raw.closed, False)
                self.assertIs(raw.readable(), True)
                self.assertIs(raw.writable(), False)
            rf.close()
            self.assertIs(rf.closed, True)
            self.assertIs(raw.closed, True)
            self.assertRaises(ValueError, rf.readline)
            self.assertRaises(ValueError, raw.readable)
        finally:
            a.close()
            b.close()

    def test_unbuffered_writer(self):
        a, b = socket.socketpair()
        try:
            wf = a.makefile("wb", buffering=0)
            for i in range(50):
                self.assertEqual(wf.write(b"ping"), 4)
                self.assertEqual(b.recv(16), b"ping")
            wf.close()
        finally:
            a.close()
            b.close()

    def test_text_mode(self):
        a, b = socket.socketpair()
        try:
            rf = b.makefile("r", encoding="utf-8", newline="\n")
            wf = a.makefile("w", encoding="utf-8", newline="\n")
            for i in range(100):
                wf.write("line %d\n" % i)
                wf.flush()
                self.assertEqual(rf.readline(), "line %d\n" % i)
            rf.close()
            wf.close()
        finally:
            a.close()
            b.close()


if __name__ == "__main__":
    unittest.main()
