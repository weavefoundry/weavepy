"""Lines of text by each kind of ending, frames cleared, struct's errors,
thread-local objects, and the system's configuration strings."""

import gc
import io
import itertools
import os
import struct
import sys
import tempfile
import threading
import traceback
import types
import unittest
import weakref


def by_hand(text, newline):
    """What reading `text` line by line gives, worked out one character at
    a time."""
    ends = ["\r\n", "\n", "\r"] if newline in (None, "") else [newline]
    lines, line, i = [], "", 0
    while i < len(text):
        for end in ends:
            if text.startswith(end, i):
                lines.append(line + ("\n" if newline is None else end))
                line = ""
                i += len(end)
                break
        else:
            line += text[i]
            i += 1
    return lines + [line] if line else lines


class LineEnds(unittest.TestCase):
    TEXTS = ["".join(t) for n in range(5) for t in
             itertools.product(("a", "\n", "\r", "\xe9\r\n"), repeat=n)]

    def test_each_way_of_reading(self):
        for newline in (None, "", "\n", "\r", "\r\n"):
            for text in self.TEXTS:
                want = by_hand(text, newline)
                raw = text.encode()

                def stream():
                    return io.TextIOWrapper(io.BytesIO(raw), "utf-8", newline=newline)

                self.assertEqual(list(stream()), want, (text, newline))
                self.assertEqual(stream().readlines(), want)
                self.assertEqual(stream().read(), "".join(want))
                f = stream()
                self.assertEqual(list(iter(f.readline, "")), want)
                f = stream()
                first = f.readline()
                self.assertEqual([first] + f.readlines(), want or [""])

    def test_across_chunks(self):
        for newline in (None, ""):
            for size in (1, 2, 3, 7, 8192):
                raw = b"one\r\ntwo\rthree\nfour\r\n\r\n\rfive\r" * 20
                f = io.TextIOWrapper(io.BytesIO(raw), "ascii", newline=newline)
                f._CHUNK_SIZE = size
                self.assertEqual(list(f), by_hand(raw.decode(), newline))

    def test_newlines_seen(self):
        for raw, seen in (
            (b"a\r\nb\r\n", "\r\n"),
            (b"a\nb\n", "\n"),
            (b"a\rb\r", "\r"),
            (b"a\r\nb\nc\r\nd\n", ("\n", "\r\n")),
            (b"a\r\nb\nc\rd\r\n", ("\r", "\n", "\r\n")),
        ):
            for newline in (None, ""):
                f = io.TextIOWrapper(io.BytesIO(raw), "ascii", newline=newline)
                self.assertIsNone(f.newlines)
                for _ in f:
                    pass
                self.assertEqual(f.newlines, seen)

    def test_readlines_with_a_hint(self):
        f = io.TextIOWrapper(io.BytesIO(b"ab\r\ncd\r\nef\r\n"), "ascii")
        self.assertEqual(f.readlines(4), ["ab\n", "cd\n"])
        self.assertEqual(f.readlines(), ["ef\n"])

    def test_a_subclass_with_steps_of_its_own(self):
        class Loud(io.TextIOWrapper):
            def __next__(self):
                return super().__next__().upper()

        f = Loud(io.BytesIO(b"ab\r\ncd\r\n"), "ascii")
        self.assertEqual(f.readlines(), ["AB\n", "CD\n"])

        class Line(io.TextIOWrapper):
            def readline(self, size=-1):
                return super().readline(size).upper()

        f = Line(io.BytesIO(b"ab\r\ncd\r\n"), "ascii")
        self.assertEqual(f.readlines(), ["AB\n", "CD\n"])

    def test_position_in_a_file(self):
        with tempfile.TemporaryDirectory() as d:
            name = os.path.join(d, "text")
            with open(name, "wb") as f:
                f.write(b"one\r\ntwo\r\nthree\r\n")
            with open(name, encoding="ascii") as f:
                places = []
                while line := f.readline():
                    places.append((f.tell(), line))
                self.assertEqual([p for p, _ in places], [5, 10, 17])
                f.seek(5)
                self.assertEqual(f.readlines(), ["two\n", "three\n"])


class FrameClear(unittest.TestCase):
    def frame(self, value):
        held = value
        return sys._getframe()

    def test_clear(self):
        class Thing:
            pass

        for _ in range(40):
            thing = Thing()
            gone = weakref.ref(thing)
            frame = self.frame(thing)
            del thing
            self.assertIsNotNone(gone())
            self.assertIsNone(frame.clear())
            gc.collect()
            self.assertIsNone(gone())
            self.assertEqual(frame.f_locals, {})
            self.assertIsNone(frame.clear())

    def test_the_method(self):
        frame = self.frame(1)
        clear = frame.clear
        self.assertIs(type(clear), types.BuiltinMethodType)
        self.assertEqual(clear.__name__, "clear")
        self.assertIs(clear.__self__, frame)
        self.assertTrue(hasattr(frame, "clear"))
        self.assertRaises(TypeError, clear, 1)
        self.assertRaises(TypeError, clear, x=1)
        self.assertIsNone(getattr(frame, "clear")())

    def test_frames_that_run(self):
        for _ in range(40):
            with self.assertRaisesRegex(RuntimeError, "executing frame"):
                sys._getframe().clear()

        def gen():
            yield sys._getframe()

        g = gen()
        with self.assertRaisesRegex(RuntimeError, "suspended frame"):
            next(g).clear()
        g = gen()
        g.gi_frame.clear()
        self.assertEqual(list(g), [])

    def test_finalizers_see_the_caller(self):
        names = []

        class Thing:
            def __del__(self):
                names.append(sys._getframe(1).f_code.co_name)

        def clears(frame):
            frame.clear()

        for _ in range(40):
            clears(self.frame(Thing()))
        gc.collect()
        self.assertEqual(names, ["clears"] * 40)

    def test_a_traceback(self):
        def raises(n, held):
            if n:
                return raises(n - 1, held)
            raise ValueError("deep")

        for _ in range(60):
            held = type("Held", (), {})()
            gone = weakref.ref(held)
            try:
                raises(3, held)
            except ValueError as e:
                kept = e
            del held
            traceback.clear_frames(kept.__traceback__)
            tb, depth = kept.__traceback__, 0
            while tb:
                depth += 1
                tb = tb.tb_next
            self.assertEqual(depth, 5)
            gc.collect()
            self.assertIsNone(gone())

    def test_assert_raises_drops_the_locals(self):
        class Thing:
            pass

        def fails(thing):
            raise KeyError("k")

        for _ in range(40):
            thing = Thing()
            gone = weakref.ref(thing)
            with self.assertRaises(KeyError) as cm:
                fails(thing)
            self.assertRaises(KeyError, fails, thing)
            self.assertIsNone(cm.exception.__traceback__)
            del thing
            gc.collect()
            self.assertIsNone(gone())


class StructErrors(unittest.TestCase):
    def test_errors(self):
        calls = [
            (struct.unpack, "<I", b"ab"),
            (struct.pack, "<B", 300),
            (struct.pack, "<B"),
            (struct.pack, "<B", 1, 2),
            (struct.pack, "<h", "text"),
            (struct.pack, "nonsense", 1),
            (struct.unpack, "nonsense", b""),
            (struct.unpack, "<I", bytearray(b"ab")),
            (struct.unpack, "<I", memoryview(b"ab")),
            (struct.Struct("<I").unpack, b"ab"),
        ]
        for f, *args in calls:
            said = set()
            for _ in range(3):
                with self.assertRaises(struct.error) as cm:
                    f(*args)
                self.assertIs(type(cm.exception), struct.error)
                self.assertIsNone(cm.exception.__cause__)
                said.add(str(cm.exception))
            self.assertEqual(len(said), 1)
        with self.assertRaisesRegex(struct.error, "requires a buffer of 4 bytes"):
            struct.unpack("<I", b"ab")
        self.assertRaises(TypeError, struct.unpack, 5, b"ab")
        self.assertRaises(TypeError, struct.unpack, "<I", 5)
        self.assertRaises(TypeError, struct.unpack, "<I")


class ThreadLocals(unittest.TestCase):
    def test_many_that_go(self):
        class Thing:
            pass

        for _ in range(50):
            local = threading.local()
            local.thing = Thing()
            gone = weakref.ref(local.thing)
            also = weakref.ref(local)
            self.assertEqual(list(vars(local)), ["thing"])
            del local
            gc.collect()
            self.assertIsNone(gone())
            self.assertIsNone(also())

    def test_a_namespace_for_each_thread(self):
        class Named(threading.local):
            made = 0

            def __init__(self, name):
                type(self).made += 1
                self.name = name

        local, plain = Named("n"), threading.local()
        plain.x = "main"
        seen, things = [], []

        class Thing:
            pass

        def work(i):
            self.assertFalse(hasattr(plain, "x"))
            plain.x = i
            plain.thing = Thing()
            things.append(weakref.ref(plain.thing))
            seen.append((local.name, plain.x))
            local.name = i

        for i in range(5):
            t = threading.Thread(target=work, args=(i,))
            t.start()
            t.join()
        self.assertEqual(seen, [("n", i) for i in range(5)])
        self.assertEqual((local.name, plain.x, Named.made), ("n", "main", 6))
        gc.collect()
        self.assertEqual([t() for t in things], [None] * 5)

    def test_arguments(self):
        self.assertRaises(TypeError, threading.local, 1)
        self.assertRaises(TypeError, threading.local, a=1)


@unittest.skipUnless(hasattr(os, "confstr"), "needs os.confstr")
class Confstr(unittest.TestCase):
    def test_confstr(self):
        self.assertIn("CS_PATH", os.confstr_names)
        path = os.confstr("CS_PATH")
        self.assertIn("/bin", path.split(":"))
        self.assertEqual(os.confstr(os.confstr_names["CS_PATH"]), path)
        for name in os.confstr_names:
            self.assertIsInstance(os.confstr(name), (str, type(None)))
        self.assertRaises(ValueError, os.confstr, "CS_NOTHING")
        self.assertRaises(TypeError, os.confstr, 1.5)
        self.assertRaises(TypeError, os.confstr)
        self.assertRaises(OSError, os.confstr, 1 << 20)


if __name__ == "__main__":
    unittest.main()
