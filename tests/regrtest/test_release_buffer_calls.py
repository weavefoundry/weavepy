"""When a class's __release_buffer__ is called."""

import gc
import io
import sys
import unittest
import weakref


class Lender:
    def __init__(self, data=b"12345678"):
        self.data = data
        self.lent = 0
        self.back = []

    def __buffer__(self, flags):
        self.lent += 1
        self.view = memoryview(self.data)
        return self.view

    def __release_buffer__(self, view):
        self.back.append(view is self.view)


class ReleaseBuffer(unittest.TestCase):
    def check(self, lender, lent):
        self.assertEqual(lender.lent, lent)
        self.assertEqual(lender.back, [True] * lent)

    def test_view_dies(self):
        o = Lender()
        for n in range(1, 4):
            v = memoryview(o)
            self.assertEqual(len(o.back), n - 1)
            del v
            self.check(o, n)

    def test_release(self):
        o = Lender()
        v = memoryview(o)
        v.release()
        self.check(o, 1)
        v.release()
        del v
        self.check(o, 1)
        with memoryview(o) as v:
            self.assertEqual(bytes(v), o.data)
        self.check(o, 2)

    def test_views_of_the_view(self):
        o = Lender()
        first = memoryview(o)
        part, whole, bytewise = first[1:3], memoryview(first), first.cast("b")
        del first
        self.assertEqual(o.back, [])
        whole.release()
        self.assertEqual((bytes(part), o.back), (b"23", []))
        del part
        self.assertEqual(o.back, [])
        del bytewise
        self.check(o, 1)

    def test_functions_that_read(self):
        o = Lender(b"12")
        out = io.BytesIO()
        target = bytearray()
        for n, (read, wanted) in enumerate([
            (bytes, b"12"),
            (bytearray, bytearray(b"12")),
            (b"-".join, None),
            (lambda o: b"-".join([o, b"3"]), b"12-3"),
            (lambda o: b"0" + o, b"012"),
            (out.write, 2),
            (int, 12),
            (float, 12.0),
            (lambda o: memoryview(b"12") == o, True),
            (lambda o: b"12".startswith(b"1") and b"3".join([o]), b"12"),
        ]):
            with self.subTest(n):
                if wanted is None:
                    self.assertRaises(TypeError, read, o)
                else:
                    self.assertEqual(read(o), wanted)
                self.assertEqual(o.back, [True] * o.lent)
        self.assertGreaterEqual(o.lent, 8)
        self.assertEqual(out.getvalue(), b"12")
        target += o
        self.assertEqual(target, b"12")
        self.assertEqual(o.back, [True] * o.lent)

    def test_functions_that_write(self):
        o = Lender(bytearray(4))
        self.assertEqual(io.BytesIO(b"abcdef").readinto(o), 4)
        self.assertEqual(o.data, b"abcd")
        self.check(o, 1)

    def test_error_is_reported(self):
        class Bad(Lender):
            def __release_buffer__(self, view):
                raise ZeroDivisionError("mine")

        said = []
        hook = sys.unraisablehook
        sys.unraisablehook = lambda args: said.append(str(args.exc_value))
        try:
            memoryview(Bad()).release()
            self.assertEqual(said, ["mine"])
            v = memoryview(Bad())
            del v
            self.assertEqual(said, ["mine"] * 2)
        finally:
            sys.unraisablehook = hook

    def test_no_memoryview(self):
        class Wrong:
            def __buffer__(self, flags):
                return b"123"

        for read in bytes, memoryview, int, float, io.BytesIO().write:
            with self.subTest(read):
                self.assertRaises(TypeError, read, Wrong())

    def test_cycle(self):
        class Quiet(Lender):
            def __release_buffer__(self, view):
                pass

        o = Quiet()
        o.kept = memoryview(o)
        gone = weakref.ref(o)
        del o
        gc.collect()
        self.assertIsNone(gone())


if __name__ == "__main__":
    unittest.main()
