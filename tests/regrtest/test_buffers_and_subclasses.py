"""Constructors, tests, patterns, and loops over buffers and over objects of
classes that derive from built-in types.
"""

import array
import gc
import re
import struct
import unittest
import weakref

ROUNDS = 400


class Text(str):
    pass


class Shout(str):
    def __iter__(self):
        return iter(self.upper())


class Row(tuple):
    pass


class Data(bytes):
    pass


class Bag(set):
    pass


class Cold(frozenset):
    pass


class Table(dict):
    pass


def settle(call, *args):
    """What `call(*args)` gives, the same in each of many rounds."""
    first = call(*args)
    for _ in range(ROUNDS):
        again = call(*args)
        if type(again) is not type(first) or again != first:
            raise AssertionError("%r, then %r" % (first, again))
    return first


class Constructors(unittest.TestCase):
    def same(self, got, want):
        self.assertIs(type(got), type(want))
        self.assertEqual(got, want)

    def test_text_of_bytes(self):
        for data in (b"abc", bytearray(b"abc"), memoryview(b"xabcx")[1:4], memoryview(bytearray(b"abc")),
                     array.array("B", b"abc"), Data(b"abc")):
            with self.subTest(data=data):
                self.same(settle(lambda: str(data, "utf-8")), "abc")
                self.same(settle(lambda: str(data, "ascii", "replace")), "abc")
                self.same(settle(lambda: str(data, "latin-1")), "abc")
        strided = memoryview(b"a-b-c-")[::2]
        for _ in range(ROUNDS):
            with self.assertRaises(TypeError):
                str(strided, "utf-8")
        self.same(settle(lambda: str(b"\xc3\xa9", "utf-8")), "\xe9")
        self.same(settle(lambda: str(memoryview(b"\xe9"), "latin-1")), "\xe9")
        self.same(settle(lambda: str(b"\xe9", "utf-8", "replace")), "\ufffd")
        for _ in range(ROUNDS):
            with self.assertRaises(UnicodeDecodeError):
                str(b"\xe9", "utf-8")
            with self.assertRaises(TypeError):
                str("abc", "utf-8")
            with self.assertRaises(LookupError):
                str(b"abc", "no-such-codec")
        view = memoryview(b"abc")
        view.release()
        for _ in range(ROUNDS):
            with self.assertRaises(TypeError):
                str(view, "utf-8")

    def test_bytes_of_arrays_and_text(self):
        a = array.array("h", [1, 2, -1])
        raw = a.tobytes()
        self.same(settle(lambda: bytes(a)), raw)
        self.same(settle(lambda: bytearray(a)), bytearray(raw))
        copy = bytearray(a)
        copy[0] = 9
        self.assertEqual(a.tobytes(), raw)
        self.same(settle(lambda: bytes(Text("ab"), "utf-8")), b"ab")
        self.same(settle(lambda: bytearray(Text("ab"), "ascii")), bytearray(b"ab"))
        for _ in range(ROUNDS):
            with self.assertRaises(TypeError):
                bytes(Text("ab"))
            with self.assertRaises(UnicodeEncodeError):
                bytes(Text("\xe9"), "ascii")

    def test_views(self):
        for x in (b"abc", bytearray(b"abc"), array.array("i", [1, 2, 3])):
            view = settle(lambda: memoryview(x))
            self.assertIs(view.obj, x)
            again = settle(lambda: memoryview(view))
            self.assertIs(again.obj, x)
            self.assertEqual(again.format, view.format)
            self.assertEqual(again.tolist(), list(x))
        view = memoryview(b"abc")
        view.release()
        for _ in range(ROUNDS):
            with self.assertRaises(ValueError):
                memoryview(view)
        a = array.array("i", [1])
        view = memoryview(a)
        with self.assertRaises(BufferError):
            a.append(2)
        view.release()
        a.append(2)

    def test_collections_of_subclasses(self):
        text = Text("hello")
        for make in (list, tuple, set, frozenset, dict.fromkeys, sorted, enumerate, reversed, zip):
            with self.subTest(make=make):
                want, got = make("hello"), make(text)
                for _ in range(ROUNDS):
                    got = make(text)
                if make in (enumerate, reversed, zip):
                    want, got = list(want), list(got)
                self.same(got, want)
        self.same(settle(lambda: list(Shout("ab"))), ["A", "B"])
        self.same(settle(lambda: set(Shout("ab"))), {"A", "B"})
        self.same(settle(lambda: dict.fromkeys(Shout("ab"), 1)), {"A": 1, "B": 1})
        self.same(settle(lambda: set(Row((1, 2, 1)))), {1, 2})
        self.same(settle(lambda: set(Bag([1, 2]))), {1, 2})
        self.same(settle(lambda: set(Table(a=1))), {"a"})
        self.same(settle(lambda: list(Table(a=1))), ["a"])
        cold = Cold([1, 2])
        got = settle(lambda: frozenset(cold))
        self.same(got, frozenset([1, 2]))
        self.assertIsNot(got, cold)
        self.assertIsNot(frozenset(cold), frozenset(cold))

    def test_a_copy_is_a_copy(self):
        bag = Bag([1])
        for _ in range(ROUNDS):
            other = set(bag)
            other.add(2)
        self.assertEqual(bag, {1})


class Operations(unittest.TestCase):
    def test_arrays_repeated(self):
        a = array.array("h", [1, 2])
        self.assertEqual(settle(lambda: a * 3), array.array("h", [1, 2] * 3))
        self.assertEqual(settle(lambda: 3 * a), array.array("h", [1, 2] * 3))
        self.assertEqual(settle(lambda: a * True), a)
        self.assertIsNot(a * 1, a)
        for n in (0, -1):
            self.assertEqual(settle(lambda: a * n), array.array("h"))
        for _ in range(ROUNDS):
            with self.assertRaises(TypeError):
                a * 1.5
        self.assertEqual(len(array.array("b", b"ab") * 1000000), 2000000)

    def test_truth_of_arrays(self):
        full, empty = array.array("i", [0]), array.array("i")
        for _ in range(ROUNDS):
            self.assertTrue(full)
            self.assertFalse(empty)
            self.assertEqual((not full, not empty), (False, True))
            self.assertEqual((bool(full), bool(empty)), (True, False))

    def test_membership(self):
        ba = bytearray(b"hello")
        self.assertTrue(settle(lambda: 104 in ba))
        self.assertFalse(settle(lambda: 120 in ba))
        self.assertTrue(settle(lambda: b"ell" in ba))
        self.assertTrue(settle(lambda: b"" in ba))
        self.assertTrue(settle(lambda: bytearray(b"lo") in ba))
        for _ in range(ROUNDS):
            with self.assertRaises(ValueError):
                256 in ba
            with self.assertRaises(TypeError):
                "h" in ba

    def test_formatting(self):
        ba, a = bytearray(b"xy"), array.array("B", b"xy")
        for x in (ba, a, b"xy", memoryview(b"xy")):
            self.assertEqual(settle(lambda: b"<%b>" % x), b"<xy>")
            self.assertEqual(settle(lambda: b"<%s %d>" % (x, 5)), b"<xy 5>")
        self.assertEqual(settle(lambda: b"%.1b|" % ba), b"x|")
        self.assertEqual(settle(lambda: b"%4b|" % ba), b"  xy|")

    def test_unpacking_slices(self):
        a = array.array("B", struct.pack("<hi", -2, 70000))
        self.assertEqual(settle(lambda: struct.unpack("<hi", a[:])), (-2, 70000))


class Patterns(unittest.TestCase):
    def subjects(self, data):
        return [bytearray(data), memoryview(data), memoryview(bytearray(b"-" + data + b"-"))[1:-1],
                array.array("B", data)]

    def test_replacement(self):
        for x in self.subjects(b"ab12cd3"):
            with self.subTest(x=x):
                for repl, want in ((b"#", b"ab#cd#"), (rb"<\g<0>>", b"ab<12>cd<3>"),
                                   (lambda m: m.group()[::-1], b"ab21cd3")):
                    got = settle(lambda: re.sub(rb"\d+", repl, x))
                    self.assertIs(type(got), bytes)
                    self.assertEqual(got, want)
                self.assertEqual(settle(lambda: re.subn(rb"\d", b"", x)), (b"abcd", 3))
                got = settle(lambda: re.sub(rb"z", b"", x))
                self.assertIs(type(got), bytes)
                self.assertEqual(got, b"ab12cd3")
                self.assertEqual(settle(lambda: re.sub(rb"\d", b"", x, count=1)), b"ab2cd3")

    def test_scans(self):
        for x in self.subjects(b"ab12cd3"):
            with self.subTest(x=x):
                spans = settle(lambda: [m.span() for m in re.finditer(rb"\d+", x)])
                self.assertEqual(spans, [(2, 4), (6, 7)])
                self.assertEqual(settle(lambda: re.findall(rb"([a-z])(\d)", x)), [(b"b", b"1"), (b"d", b"3")])
                self.assertEqual(settle(lambda: re.split(rb"\d+", x)), [b"ab", b"cd", b""])
                for m in re.finditer(rb"[a-z]+", x):
                    self.assertIs(m.string, x)
                    self.assertIs(type(m.group()), bytes)
        long = bytearray(b"a1" * 600)
        self.assertEqual(sum(1 for _ in re.finditer(rb"\d", long)), 600)

    def test_a_scanned_buffer_is_locked(self):
        for _ in range(3):
            data = bytearray(b"a1b2")
            found = re.finditer(rb"\d", data)
            with self.assertRaises(BufferError):
                data.extend(b"x" * 400)
            self.assertEqual([m.group() for m in found], [b"1", b"2"])
            del found
            gc.collect()
            data.extend(b"x" * 400)
            self.assertEqual(len(data), 404)

    def test_a_subject_that_changes(self):
        ba = bytearray(b"a1b2c3")
        found = []
        for m in re.finditer(rb"\d", ba):
            found.append(m.group())
            ba[5:6] = b"9"
        self.assertEqual(found, [b"1", b"2", b"9"])

    def test_the_wrong_kind(self):
        for _ in range(ROUNDS):
            with self.assertRaises(TypeError):
                re.sub("a", "b", bytearray(b"a"))
            with self.assertRaises(TypeError):
                re.sub(rb"a", "b", bytearray(b"a"))
            with self.assertRaises(TypeError):
                re.findall(rb"a", "a")


class Loops(unittest.TestCase):
    def test_each_kind(self):
        def items(x):
            out = []
            for v in x:
                out.append(v)
            return out

        for x in (Text("h\xe9llo"), Text(""), Row((1, 2)), Data(b"abc"), Bag([1]), Cold([2]), Table(a=1)):
            with self.subTest(x=x):
                base = type(x).__mro__[1]
                self.assertEqual(settle(items, x), list(base(x)))
        self.assertEqual(settle(items, Shout("ab")), ["A", "B"])

    def test_it_lives_as_long_as_the_loop(self):
        events = []

        class Dying(str):
            def __del__(self):
                events.append("gone")

        def run():
            for c in Dying("ab"):
                events.append(c)
            events.append("after")

        for _ in range(ROUNDS):
            del events[:]
            run()
            gc.collect(0)
            self.assertEqual(events, ["a", "b", "gone", "after"])

    def test_dropped_partway(self):
        def first(x):
            for c in x:
                return c

        for _ in range(ROUNDS):
            row = Row(("a", "b"))
            it = iter(row)
            self.assertEqual(next(it), "a")
            self.assertEqual(first(row), "a")
            ref = weakref.ref(it) if hasattr(it, "__weakref__") else None
            del it
            self.assertTrue(ref is None or ref() is None)


if __name__ == "__main__":
    unittest.main()
