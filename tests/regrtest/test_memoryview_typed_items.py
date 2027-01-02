"""`view[i]` of typed 1-D memoryviews (`cast("I")`, `cast("d")`), in hot
loops, including views the subscript holds alone.

Every simple format must read as CPython unpacks it; negative and
out-of-range indexes, released views, multi-dimensional and 0-dim views,
and views over an exporter whose buffer release runs code must answer
as the general subscript does.
"""

import array
import struct
import unittest

BUF = struct.pack("<8I", *range(100, 108))


class Exporter:
    def __init__(self):
        self.data = bytearray(BUF)
        self.released = 0

    def __buffer__(self, flags):
        return memoryview(self.data)

    def __release_buffer__(self, view):
        self.released += 1


class MemoryviewTypedItems(unittest.TestCase):
    def test_temporary_views(self):
        for i in range(4000):
            self.assertEqual(memoryview(BUF).cast("I")[3], 103)
            self.assertEqual(memoryview(BUF).cast("I")[-1], 107)
            k = i % 16
            want = 100 + k // 2 if k % 2 == 0 else 0
            self.assertEqual(memoryview(bytearray(BUF)).cast("H")[k], want)

    def test_formats(self):
        for fmt in "bBhHiIlLqQnNfd?":
            size = struct.calcsize(fmt)
            raw = bytes(range(1, 8 * size + 1))
            m = memoryview(raw).cast(fmt)
            want = [struct.unpack_from(fmt, raw, k * size)[0] for k in range(8)]
            for _ in range(300):
                for k in range(-8, 8):
                    self.assertEqual(m[k], want[k])
                    self.assertIs(type(m[k]), type(want[k]))

    def test_errors(self):
        m = memoryview(BUF).cast("I")
        for _ in range(500):
            with self.assertRaises(IndexError):
                m[8]
            with self.assertRaises(IndexError):
                m[-9]
        m2 = memoryview(BUF).cast("B", shape=[4, 8])
        with self.assertRaises(NotImplementedError):
            m2[0]
        self.assertEqual(m2[1, 2], BUF[10])
        z = memoryview(BUF[:4]).cast("I", shape=[])
        with self.assertRaises(TypeError):
            z[0]
        m.release()
        with self.assertRaises(ValueError):
            m[0]

    def test_exporter_release_runs(self):
        e = Exporter()
        for i in range(500):
            self.assertEqual(memoryview(e).cast("I")[i % 8], 100 + i % 8)
            m = memoryview(e)
            self.assertEqual(m.cast("I")[1], 101)
            m.release()
        self.assertGreaterEqual(e.released, 500)

    def test_array_views(self):
        a = array.array("d", [0.5, 1.5, 2.5])
        for _ in range(2000):
            self.assertEqual(memoryview(a)[1], 1.5)
        b = array.array("i", [-1, 2, -3])
        for _ in range(2000):
            self.assertEqual(memoryview(b)[2], -3)


if __name__ == "__main__":
    unittest.main()
