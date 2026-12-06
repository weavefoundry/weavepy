"""`for` loops that step a `struct.iter_unpack` iterator in place.

Compiled code reads each record off the buffer and, at the end, lets the
iterator's buffer export go with no `StopIteration` raised. Each case runs
hot and must agree with CPython: a `bytearray` can be resized once a loop
has finished with it but not while one is partway through, a memoryview
can be released after the loop, and iterators nested or held after their
end behave as before.
"""

import struct
import unittest

N = 600


class UnpackIteratorForStepTests(unittest.TestCase):
    def test_records(self):
        data = bytes(range(64))

        def run():
            out = None
            for _ in range(N):
                out = []
                for (v,) in struct.iter_unpack("<I", data):
                    out.append(v)
            return out

        self.assertEqual(run(), [v for (v,) in struct.iter_unpack("<I", data)])
        self.assertEqual(len(run()), 16)

    def test_bytearray_export_released_at_end(self):
        def run():
            ba = None
            for _ in range(N):
                ba = bytearray(range(16))
                total = 0
                for (a, b) in struct.iter_unpack("<HH", ba):
                    total += a + b
                ba.append(0)
            return len(ba), total

        self.assertEqual(run(), (17, sum(struct.unpack("<8H", bytes(range(16))))))

    def test_bytearray_export_held_partway(self):
        def run():
            caught = 0
            for _ in range(N):
                ba = bytearray(range(16))
                it = struct.iter_unpack("<I", ba)
                for (v,) in it:
                    break
                try:
                    ba.append(0)
                except BufferError:
                    caught += 1
                for _ in it:
                    pass
                ba.append(0)
            return caught

        self.assertEqual(run(), N)

    def test_memoryview_released_after_loop(self):
        def run():
            ok = 0
            for _ in range(N):
                mv = memoryview(bytes(range(32)))
                for (v,) in struct.iter_unpack("<Q", mv):
                    pass
                mv.release()
                ok += 1
            return ok

        self.assertEqual(run(), N)

    def test_nested_and_finished(self):
        data = bytes(range(8))

        def run():
            out = None
            for _ in range(N):
                out = []
                outer = struct.iter_unpack("<H", data)
                for (a,) in outer:
                    for (b,) in struct.iter_unpack("<B", data[:2]):
                        out.append(a + b)
                out.append(list(outer))
                out.append(next(outer, "end"))
            return out

        expected = []
        for (a,) in struct.iter_unpack("<H", data):
            for (b,) in struct.iter_unpack("<B", data[:2]):
                expected.append(a + b)
        expected += [[], "end"]
        self.assertEqual(run(), expected)

    def test_struct_method_iterator(self):
        s = struct.Struct("<hb")
        data = bytes(range(30))

        def run():
            out = None
            for _ in range(N):
                out = [x + y for x, y in s.iter_unpack(data)]
            return out

        self.assertEqual(run(), [x + y for x, y in s.iter_unpack(data)])


if __name__ == "__main__":
    unittest.main()
