"""Buffered readers over Python raw streams seek within what they hold."""
import bz2
import io
import random
import unittest

DATA = bytes(range(256)) * 40


class Raw(io.RawIOBase):
    def __init__(self, data=DATA):
        self.data = data
        self.at = 0
        self.calls = []

    def readable(self):
        return True

    def seekable(self):
        return True

    def readinto(self, buffer):
        part = self.data[self.at:self.at + len(buffer)]
        buffer[:len(part)] = part
        self.at += len(part)
        self.calls.append("read")
        return len(part)

    def seek(self, where, whence=0):
        self.at = where + (0, self.at, len(self.data))[whence]
        self.calls.append("seek")
        return self.at

    def tell(self):
        return self.at


class Writable(Raw):
    def writable(self):
        return True

    def write(self, data):
        data = bytes(data)
        self.data = (self.data[:self.at] + data
                     + self.data[self.at + len(data):])
        self.at += len(data)
        return len(data)


class SeekTest(unittest.TestCase):
    def test_no_raw_seek_within_the_buffer(self):
        raw = Raw()
        reader = io.BufferedReader(raw, 1024)
        self.assertEqual(reader.read(100), DATA[:100])
        raw.calls.clear()
        for where in (10, 500, 0, 1020, 99):
            self.assertEqual(reader.seek(where), where)
            self.assertEqual(reader.tell(), where)
            self.assertEqual(reader.read(1), DATA[where:where + 1])
        self.assertEqual(reader.seek(7, 1), 107)
        self.assertEqual(reader.read(4), DATA[107:111])
        self.assertEqual(reader.seek(-11, 1), 100)
        self.assertEqual(reader.read(4), DATA[100:104])
        self.assertNotIn("seek", raw.calls)
        self.assertNotIn("read", raw.calls)

    def test_random_seeks(self):
        rng = random.Random(5)
        for size in (16, 100, 1024):
            reader = io.BufferedReader(Raw(), size)
            at = 0
            for _ in range(3000):
                kind = rng.randrange(5)
                if kind == 0:
                    at = rng.randrange(len(DATA) + 50)
                    self.assertEqual(reader.seek(at), at)
                elif kind == 1:
                    step = rng.randrange(-min(at, 200), 200)
                    at += step
                    self.assertEqual(reader.seek(step, 1), at)
                elif kind == 2:
                    back = rng.randrange(300)
                    at = len(DATA) - back
                    self.assertEqual(reader.seek(-back, 2), at)
                else:
                    count = rng.choice((0, 1, 5, 40, 2000))
                    got = (reader.read(count) if kind == 3
                           else reader.peek(count)[:count])
                    self.assertTrue(DATA[at:].startswith(got))
                    if kind == 3:
                        self.assertEqual(got, DATA[at:at + count])
                        at += len(got)
                self.assertEqual(reader.tell(), at)

    def test_writes_between(self):
        rng = random.Random(6)
        model = bytearray(DATA)
        raw = Writable()
        stream = io.BufferedRandom(raw, 64)
        at = 0
        for _ in range(2000):
            kind = rng.randrange(3)
            if kind == 0:
                at = rng.randrange(len(model))
                self.assertEqual(stream.seek(at), at)
            elif kind == 1:
                got = stream.read(rng.randrange(1, 90))
                self.assertEqual(got, bytes(model[at:at + len(got)]))
                at += len(got)
            else:
                data = bytes(rng.randrange(256)
                             for _ in range(rng.randrange(1, 90)))
                stream.write(data)
                model[at:at + len(data)] = data
                at += len(data)
            self.assertEqual(stream.tell(), at)
        stream.flush()
        self.assertEqual(raw.data, bytes(model))

    def test_decompressed(self):
        packed = bz2.compress(DATA)
        with bz2.open(io.BytesIO(packed)) as stream:
            for where in (5, 3000, 2999, 0, 9000, 8999, 10):
                stream.seek(where)
                self.assertEqual(stream.read(9), DATA[where:where + 9])
            self.assertEqual(stream.seek(-3, 2), len(DATA) - 3)
            self.assertEqual(stream.read(), DATA[-3:])

    def test_a_place_that_does_not_move(self):
        # As a character device's.
        class Still(Raw):
            def seek(self, offset, whence=0):
                return 0

            def tell(self):
                return 0

        reader = io.BufferedReader(Still(), 64)
        self.assertEqual(reader.read(1), DATA[:1])
        self.assertEqual(reader.tell(), 0)
        self.assertEqual(reader.seek(0, io.SEEK_CUR), 0)
        self.assertEqual(reader.read(2), DATA[1:3])

    def test_bad_seeks(self):
        reader = io.BufferedReader(Raw(), 64)
        reader.read(5)
        self.assertRaises(ValueError, reader.seek, 0, 9)
        self.assertRaises(TypeError, reader.seek, "a")
        reader.close()
        self.assertRaises(ValueError, reader.seek, 0)


if __name__ == "__main__":
    unittest.main()
