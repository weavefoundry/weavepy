"""Special methods called by name on built-in values, and small calls whose
paths are their own: ``print``, ``BytesIO.read1``, finished generators."""

import datetime
import decimal
import io
import types
import unittest


class SpecialMethods(unittest.TestCase):
    def test_truth_and_numbers(self):
        for _ in range(3):
            self.assertIs(None.__bool__(), False)
            self.assertIs(type(None).__bool__(None), False)
            with self.assertRaises(TypeError):
                NotImplemented.__bool__()
            for name in ("__index__", "__int__", "__trunc__", "conjugate"):
                v = getattr(True, name)()
                self.assertIs(type(v), int)
                self.assertEqual(v, 1)
            self.assertEqual(True.__getnewargs__(), (1,))

    def test_attributes_of_functions(self):
        def f():
            pass

        f.__setattr__("q", 1)
        self.assertEqual(f.q, 1)
        object.__setattr__(f, "r", 2)
        self.assertEqual(f.r, 2)
        f.__delattr__("q")
        self.assertFalse(hasattr(f, "q"))
        object.__delattr__(f, "r")
        self.assertFalse(hasattr(f, "r"))
        f.__setattr__("__name__", "g")
        self.assertEqual(f.__name__, "g")
        with self.assertRaises(TypeError):
            f.__setattr__("__name__", 3)
        with self.assertRaises(AttributeError):
            f.__delattr__("zz")
        s = types.SimpleNamespace(a=1)
        s.__setattr__("b", 2)
        self.assertEqual(s.b, 2)

    def test_reduce(self):
        self.assertEqual({1}.__reduce__(), (set, ([1],), None))
        self.assertEqual(frozenset([1]).__reduce__(), (frozenset, ([1],), None))
        self.assertEqual(
            bytearray(b"a").__reduce__(), (bytearray, ("a", "latin-1"), None)
        )
        self.assertEqual(range(3).__reduce__(), (range, (0, 3, 1)))
        self.assertEqual(slice(1).__reduce__(), (slice, (None, 1, None)))
        with self.assertRaises(TypeError):
            (lambda: 0).__reduce_ex__(2)


class MixedDates(unittest.TestCase):
    def test_unrelated_operands_raise(self):
        delta = datetime.timedelta(seconds=1)
        number = decimal.Decimal(1)
        for a, b in ((delta, number), (number, delta)):
            for _ in range(3):
                with self.assertRaises(TypeError):
                    a + b
                with self.assertRaises(TypeError):
                    a < b
                self.assertFalse(a == b)

    def test_a_date_less_a_datetime(self):
        day = datetime.date(2026, 12, 31)
        with self.assertRaises(TypeError):
            day - datetime.datetime(2026, 12, 30)


class Recorder:
    def __init__(self):
        self.writes = []

    def write(self, s):
        self.writes.append(s)


class Printing(unittest.TestCase):
    def test_pieces_reach_a_python_stream(self):
        out = Recorder()
        for args, kwargs, want in (
            ((), {}, ["\n"]),
            (("ab",), {}, ["ab", "\n"]),
            (("a", 1), {}, ["a", " ", "1", "\n"]),
            (("a", "b"), {"sep": "-", "end": ""}, ["a", "-", "b", ""]),
        ):
            out.writes.clear()
            print(*args, file=out, **kwargs)
            self.assertEqual("".join(out.writes), "".join(want))
            self.assertEqual([w for w in out.writes if w], [w for w in want if w])

    def test_to_text(self):
        out = io.StringIO()
        print("ab", None, 1.5, file=out)
        print(file=out)
        print("x", "y", sep="", end="!", file=out)
        self.assertEqual(out.getvalue(), "ab None 1.5\n\nxy!")


class SmallCalls(unittest.TestCase):
    def test_read1(self):
        b = io.BytesIO(b"abcdef")
        self.assertEqual(b.read1(2), b"ab")
        self.assertEqual(b.read1(), b"cdef")
        self.assertEqual(b.read1(), b"")
        self.assertEqual(io.BytesIO(b"abc").read1(-1), b"abc")
        b.close()
        with self.assertRaises(ValueError):
            b.read1()

    def test_frames_of_finished_generators(self):
        def gen():
            yield 1

        g = gen()
        frame = g.gi_frame
        self.assertIs(frame.f_generator, g)
        self.assertEqual(list(g), [1])
        self.assertIsNone(g.gi_frame)
        self.assertIsNone(frame.f_generator)

    def test_text_of_a_view_with_gaps(self):
        view = memoryview(b"abcdef")
        with self.assertRaises((TypeError, BufferError)):
            str(view[::2], "utf-8")
        self.assertEqual(str(view[1:3], "utf-8"), "bc")
        view.release()
        with self.assertRaises((TypeError, ValueError)):
            str(view, "utf-8")


if __name__ == "__main__":
    unittest.main()
