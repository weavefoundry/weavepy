"""Pickled buffers with a zero in their shape, maps that a view still uses,
and errors that an object's own methods raise while it is read."""

import mmap
import pickle
import sys
import tempfile
import unittest


class NoSize(unittest.TestCase):
    def test_in_band(self):
        for data in b"", bytearray(), b"abc", bytearray(b"abc"):
            view = memoryview(data)
            got = pickle.loads(pickle.dumps(pickle.PickleBuffer(view), protocol=5))
            self.assertEqual(got, data)
            self.assertIs(type(got), type(data))

    def test_raw(self):
        for data in b"", bytearray():
            raw = pickle.PickleBuffer(data).raw()
            self.assertEqual((raw.nbytes, raw.format, raw.ndim), (0, "B", 1))
            self.assertEqual(raw.readonly, type(data) is bytes)

    def test_out_of_band(self):
        kept = []
        text = pickle.dumps(
            pickle.PickleBuffer(bytearray()), protocol=5, buffer_callback=kept.append
        )
        self.assertEqual(bytes(pickle.loads(text, buffers=kept)), b"")


class Maps(unittest.TestCase):
    def test_a_view_keeps_the_map_open(self):
        with tempfile.TemporaryFile() as file:
            file.write(b"four" * 1024)
            file.flush()
            m = mmap.mmap(file.fileno(), 0)
            view = memoryview(m)
            with self.assertRaisesRegex(
                BufferError, "cannot close exported pointers exist"
            ):
                m.close()
            self.assertFalse(m.closed)
            self.assertEqual(bytes(view[:4]), b"four")
            part = view[4:8]
            view.release()
            with self.assertRaises(BufferError):
                m.close()
            part.release()
            m.close()
            self.assertTrue(m.closed)
            m.close()

    def test_with(self):
        with tempfile.TemporaryFile() as file:
            file.write(b"four")
            file.flush()
            with mmap.mmap(file.fileno(), 0) as m:
                self.assertEqual(m[:], b"four")
                self.assertEqual(m.find(b"ur"), 2)
                self.assertEqual(bytes(m), b"four")
                self.assertEqual(b"".join([m]), b"four")
            self.assertTrue(m.closed)


class EndlessLeaves(unittest.TestCase):
    """What calls itself through a builtin stops at the recursion limit."""

    def check(self, call):
        for _ in range(5):
            with self.assertRaises(RecursionError):
                call()

    def test_properties(self):
        class C:
            @property
            def a(self):
                return getattr(self, "a")

            @property
            def b(self):
                return getattr(self, "b", None)

            @property
            def c(self):
                return getattr(self, "d")

            @property
            def d(self):
                return self.c

        c = C()
        self.check(lambda: c.a)
        self.check(lambda: c.b)
        self.check(lambda: c.c)
        self.check(lambda: getattr(c, "d"))

    def test_comparisons(self):
        class C:
            def __lt__(self, other):
                return min(self, other)

            def __gt__(self, other):
                return max(self, other)

        self.check(lambda: C() < C())
        self.check(lambda: min(C(), C()))
        self.check(lambda: max(C(), C()))

    def test_deep_but_not_endless(self):
        class C:
            def __init__(self, n):
                self.n = n
                self.next = C(n - 1) if n else None

            @property
            def depth(self):
                return getattr(self.next, "depth") + 1 if self.next else 0

        for n in 0, 1, 5, 9, 40, 100:
            c = C(n)
            for _ in range(200):
                self.assertEqual(c.depth, n)


if __name__ == "__main__":
    unittest.main()
