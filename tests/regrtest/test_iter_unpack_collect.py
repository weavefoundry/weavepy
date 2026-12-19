"""Collecting a `struct.iter_unpack` iterator (`list(it)`, `tuple(it)`,
`sorted(it)`) in hot loops.

The chunks still to come are read at once while the iterator's class
keeps its own methods; the iterator must be left exhausted, a partly
stepped one must give only the rest, every buffer kind must read the
same, and a `bytearray` must stay unresizable until the iteration ends.
"""

import struct
import unittest

BUF = struct.pack("<10I", *range(10))
ROWS = [(i,) for i in range(10)]


class IterUnpackCollect(unittest.TestCase):
    def test_loops(self):
        for i in range(3000):
            self.assertEqual(list(struct.iter_unpack("<I", BUF)), ROWS)
        s = struct.Struct("<HH")
        for i in range(3000):
            self.assertEqual(
                tuple(s.iter_unpack(BUF)),
                tuple(struct.iter_unpack("<HH", BUF)),
            )
        self.assertEqual(
            sorted(struct.iter_unpack("<i", struct.pack("<3i", 3, -1, 2))),
            [(-1,), (2,), (3,)],
        )

    def test_buffer_kinds(self):
        for buf in (BUF, bytearray(BUF), memoryview(BUF), memoryview(bytearray(BUF))):
            for _ in range(200):
                self.assertEqual(list(struct.iter_unpack("<I", buf)), ROWS)

    def test_rest_and_exhaustion(self):
        for k in range(11):
            it = struct.iter_unpack("<I", BUF)
            for _ in range(k):
                next(it)
            self.assertEqual(list(it), ROWS[k:])
            self.assertEqual(list(it), [])
            self.assertEqual(it.__length_hint__(), 0)
            with self.assertRaises(StopIteration):
                next(it)

    def test_bytearray_export(self):
        for collect in (list, tuple):
            ba = bytearray(BUF)
            it = struct.iter_unpack("<I", ba)
            next(it)
            with self.assertRaises(BufferError):
                del ba[4:]
            with self.assertRaises(BufferError):
                ba.append(1)
            self.assertEqual(collect(it), tuple(ROWS[1:]) if collect is tuple else ROWS[1:])
            ba.append(1)
            del ba[4:]
            self.assertEqual(len(ba), 4)
        ba = bytearray(BUF)
        it = struct.iter_unpack("<I", ba)
        for _ in range(10):
            next(it)
        with self.assertRaises(BufferError):
            ba.append(1)
        with self.assertRaises(StopIteration):
            next(it)
        ba.append(1)
        self.assertEqual(len(ba), 41)


if __name__ == "__main__":
    unittest.main()
