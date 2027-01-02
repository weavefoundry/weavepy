"""Sets filled from every kind of iterable; subclasses of the io streams and
of decimal.Context."""

import decimal
import gc
import io
import os
import tempfile
import unittest
import weakref


class SetSources(unittest.TestCase):
    def sources(self):
        d = {"a": 1, "b": 2, 3: "a", 2.5: None}
        yield []
        yield [1, 2, 3, 2, 1, True, 1.0, "a", None, b"a", (1, "x")]
        yield (5, 6, 7)
        yield "hello"
        yield "h\xe9llo\u20ac"
        yield ""
        yield range(0)
        yield range(100)
        yield range(10, -10, -3)
        yield range(-5, 5, 4)
        yield range(2**63 - 3, 2**63 + 3)
        yield range(-(2**63) + 2, -(2**63) - 3, -1)
        yield range(2**70, 2**70 + 3)
        yield d
        yield d.keys()
        yield d.values()
        yield d.items()
        yield {1, "a", 9}
        yield frozenset(["z", 0])
        yield b"bytes"
        yield bytearray(b"bytes")

    def test_update_and_union(self):
        for start in (set(), {1, "a", 2.5}, set(range(60))):
            for source in self.sources():
                want = {}
                for x in list(start) + list(source):
                    want.setdefault(x, x)
                for _ in range(3):
                    s = set(start)
                    self.assertIsNone(s.update(source))
                    self.assertEqual(s, set(want))
                    # The first of equal items stays.
                    for x in s:
                        self.assertIs(type(x), type(want[x]))
                    u = start.union(source)
                    self.assertEqual(u, s)
                    self.assertIs(type(u), set)
                    f = frozenset(start).union(source)
                    self.assertEqual(f, s)
                    self.assertIs(type(f), frozenset)
                    self.assertEqual(start.union(source, source, "xy"), s | set("xy"))
                    self.assertEqual(set(start).union(iter(source)), s)
                    self.assertEqual(start.union(x for x in source), s)
                    s = set(start)
                    s.update(iter(source), source, (9,))
                    self.assertEqual(s, set(want) | {9})

    def test_itself(self):
        s = {1, 2, 3}
        s.update(s)
        self.assertEqual(s, {1, 2, 3})
        u = s.union()
        self.assertEqual(u, s)
        self.assertIsNot(u, s)
        self.assertEqual(s.union(s), s)

    def test_unhashable(self):
        for bad in ([[]], ({},), [1, set()], {1: []}.values()):
            s = {1, 2}
            self.assertRaises(TypeError, s.update, bad)
            self.assertRaises(TypeError, s.union, bad)
            self.assertEqual(s, {1, 2})
        s = {0}
        with self.assertRaises(TypeError):
            s.update([1, 2, [], 3])
        self.assertEqual(s, {0, 1, 2})
        self.assertRaises(TypeError, s.update, 5)
        self.assertRaises(TypeError, s.union, 5)

    def test_keys_that_compare_in_python(self):
        class Key:
            def __init__(self, n):
                self.n = n

            def __hash__(self):
                return hash(self.n)

            def __eq__(self, other):
                if self.n == 7:
                    raise ZeroDivisionError
                return self.n == getattr(other, "n", other)

        for _ in range(20):
            s = {Key(1), Key(2)}
            s.update([1, 2, 3])
            self.assertEqual(len(s), 3)
            self.assertEqual(len({Key(1)}.union((1, 5))), 2)
            self.assertEqual(len({1, 2}.union([Key(1), Key(9)])), 3)
            s = {Key(7)}
            self.assertRaises(ZeroDivisionError, s.update, [7])
            self.assertRaises(ZeroDivisionError, s.union, range(5, 9))

    def test_changed_while_read(self):
        s = {1}

        class Grows:
            def __hash__(self):
                s.add("grown")
                return 5

        s.update([2, Grows(), 3])
        self.assertEqual(len(s), 5)
        self.assertIn("grown", s)


class StreamSubclasses(unittest.TestCase):
    def test_readline_of_ones_own(self):
        class Text(io.TextIOWrapper):
            def readline(self, *args):
                return super().readline(*args).upper()

        class Raw(io.BufferedReader):
            def readline(self, *args):
                return super().readline(*args).upper()

        for make, want in (
            (lambda: Text(io.BytesIO(b"ab\ncd\r\nef"), "ascii"), ["AB\n", "CD\n", "EF"]),
            (lambda: Raw(io.BytesIO(b"ab\ncd\nef")), [b"AB\n", b"CD\n", b"EF"]),
        ):
            for _ in range(20):
                self.assertEqual(list(make()), want)
                self.assertEqual([line for line in make()], want)
                self.assertEqual(make().readlines(), want)
                self.assertEqual(next(make()), want[0])

    def test_readline_that_gives_no_text(self):
        class Text(io.TextIOWrapper):
            def readline(self, *args):
                return 5

        with self.assertRaises(OSError):
            next(Text(io.BytesIO(b"ab\n"), "ascii"))

    def test_cycles_are_collected(self):
        class B(io.BytesIO):
            pass

        class S(io.StringIO):
            pass

        class F(io.FileIO):
            pass

        with tempfile.TemporaryDirectory() as d:
            name = os.path.join(d, "f")
            with open(name, "wb") as f:
                f.write(b"x")
            for make in (B, S, lambda: F(name)):
                stream = make()
                stream.me = [stream]
                stream.read_too = stream.read
                gone = weakref.ref(stream)
                stream.close()
                del stream
                gc.collect()
                self.assertIsNone(gone())


class Contexts(unittest.TestCase):
    def test_a_subclass_has_attributes(self):
        class Context(decimal.Context):
            pass

        c = Context(prec=5)
        c.name = "five"
        self.assertEqual(c.name, "five")
        self.assertEqual(c.prec, 5)
        c.prec = 7
        self.assertEqual(c.divide(decimal.Decimal(1), 3), decimal.Decimal("0.3333333"))
        with self.assertRaises(AttributeError):
            decimal.Context().name = 1
        with self.assertRaises(AttributeError):
            del c.prec


if __name__ == "__main__":
    unittest.main()
