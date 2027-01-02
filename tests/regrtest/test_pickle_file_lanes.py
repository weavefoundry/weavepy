"""`pickle.dump`/`pickle.load` on files and `Pickler`/`Unpickler` objects
write and read what the pure engine does: the same bytes, the same file
position after a load, the same memo across the dumps and loads of one
object, and every hook (`persistent_id`, `dispatch_table`,
`reducer_override`, `find_class`, subclasses) still in charge."""
import copyreg
import io
import os
import pickle
import tempfile
import threading
import unittest


class Point:
    def __init__(self, x, y):
        self.x = x
        self.y = y

    def __eq__(self, other):
        return type(other) is Point and (self.x, self.y) == (other.x, other.y)


class Slotted:
    __slots__ = ("a", "b")

    def __init__(self, a, b):
        self.a = a
        self.b = b

    def __eq__(self, other):
        return type(other) is Slotted and (self.a, self.b) == (other.a, other.b)


class Reduced:
    def __init__(self, v):
        self.v = v

    def __reduce__(self):
        return (Reduced, (self.v,))

    def __eq__(self, other):
        return type(other) is Reduced and self.v == other.v


class Tagged:
    def __init__(self, tag):
        self.tag = tag


def tagged_reduce(obj):
    return (Tagged, ("via table " + obj.tag,))


BIG = 64 * 1024

VALUES = [
    None, True, False, 0, 1, 46, 255, 256, -1, 2**40, 2**100, 1.5, "", "a",
    "héllo", b"", b"xy", bytearray(b"abc"), (), (1,), (1, 2, 3, 4), [], [46],
    {}, {"k": [1, 2, {"z": None}]}, {1, 2, 3}, frozenset("ab"),
    [Point(1, 2), Point(3, [4])],
    list(range(3000)), ["s%d" % i for i in range(2000)],
    {"k%d" % i: (i, float(i)) for i in range(500)},
    b"q" * BIG, "u" * (BIG + 16), bytearray(b"z") * (BIG + 3),
    [1, 46, b"w" * BIG, 46], [b"a" * BIG, "b" * BIG, 46],
    [list(range(40000)), b"t" * (2 * BIG), list(range(40000))],
    Reduced([1, 2]), [Reduced(1), Point(Reduced(2), 3)], 1 + 2j,
]
# (The default reduction of a class with `__slots__` needs protocol 2.)
SLOT_VALUES = [Slotted("a", {"b": 1}), [Slotted(1, 2), Point(Slotted(3, 4), 5)]]


def values_for(proto):
    return VALUES + SLOT_VALUES if proto >= 2 else VALUES


class OnlyRead:
    """A file with nothing but `read` and `readline`, which counts what
    it hands out."""

    def __init__(self, data):
        self.data = data
        self.pos = 0

    def read(self, n=-1):
        if n is None or n < 0:
            n = len(self.data) - self.pos
        out = self.data[self.pos:self.pos + n]
        self.pos += len(out)
        return out

    def readline(self):
        i = self.data.find(b"\n", self.pos)
        end = len(self.data) if i < 0 else i + 1
        out = self.data[self.pos:end]
        self.pos = end
        return out


class Chunks:
    def __init__(self):
        self.chunks = []

    def write(self, chunk):
        self.chunks.append(chunk)

    def joined(self):
        return b"".join(self.chunks)


def pure_dumps(obj, proto):
    f = io.BytesIO()
    pickle._Pickler(f, proto).dump(obj)
    return f.getvalue()


class DumpTests(unittest.TestCase):
    def test_dump_writes_what_dumps_returns(self):
        for proto in range(pickle.HIGHEST_PROTOCOL + 1):
            for v in values_for(proto):
                want = pure_dumps(v, proto)
                with self.subTest(proto=proto, v=repr(v)[:40]):
                    f = io.BytesIO()
                    pickle.dump(v, f, proto)
                    self.assertEqual(f.getvalue(), want)
                    f = io.BytesIO()
                    pickle.Pickler(f, proto).dump(v)
                    self.assertEqual(f.getvalue(), want)
                    self.assertEqual(pickle.dumps(v, proto), want)

    def test_default_and_keyword_protocols(self):
        v = {"a": [1, 2, 3]}
        f = io.BytesIO()
        pickle.dump(v, f)
        self.assertEqual(f.getvalue(), pickle.dumps(v))
        f = io.BytesIO()
        pickle.dump(v, f, protocol=-1)
        self.assertEqual(f.getvalue(), pickle.dumps(v, pickle.HIGHEST_PROTOCOL))
        f = io.BytesIO()
        pickle.dump(v, file=f, protocol=4, fix_imports=False)
        self.assertEqual(f.getvalue(), pickle.dumps(v, 4))

    def test_bad_arguments(self):
        with self.assertRaises(TypeError):
            pickle.dump(1, object())
        with self.assertRaises(ValueError):
            pickle.dump(1, io.BytesIO(), pickle.HIGHEST_PROTOCOL + 1)
        with self.assertRaises(TypeError):
            pickle.dump(1)
        f = io.BytesIO()
        with self.assertRaises((pickle.PicklingError, TypeError, AttributeError)):
            pickle.dump(lambda: 0, f)

    def test_write_sizes(self):
        objects = [(str(i).encode(), i % 42, {"i": str(i)}) for i in range(10000)]
        objects.append("0123456789abcdef" * (BIG // 16 + 1))
        for dump in (lambda w: pickle.dump(objects, w, 4),
                     lambda w: pickle.Pickler(w, 5).dump(objects)):
            w = Chunks()
            dump(w)
            data = w.joined()
            self.assertEqual(pickle.loads(data), objects)
            frames = data.count(b"\x95")
            sizes = [len(c) for c in w.chunks]
            self.assertGreater(len(sizes), 1)
            self.assertLessEqual(len(sizes), 2 * frames + 3)
            for size in sizes:
                self.assertLess(size, 2 * BIG)
        w = Chunks()
        pickle.dump([1, 2, 3], w)
        self.assertEqual(len(w.chunks), 1)

    def test_pickler_memo_across_dumps(self):
        shared = ["shared", {"k": 1}]
        other = (shared, "tail")
        want = io.BytesIO()
        p = pickle._Pickler(want, 4)
        p.dump(shared)
        p.dump(other)
        p.dump(shared)
        got = io.BytesIO()
        p = pickle.Pickler(got, 4)
        p.dump(shared)
        p.dump(other)
        p.dump(shared)
        self.assertEqual(got.getvalue(), want.getvalue())
        got.seek(0)
        u = pickle.Unpickler(got)
        a = u.load()
        b = u.load()
        c = u.load()
        self.assertEqual(a, shared)
        self.assertIs(b[0], a)
        self.assertIs(c, a)

    def test_pickler_memo_with_instances(self):
        objs = [Point(1, "one"), Slotted("s", [1]), Point(2, "two")]
        want = io.BytesIO()
        p = pickle._Pickler(want, 5)
        got = io.BytesIO()
        q = pickle.Pickler(got, 5)
        for v in (objs, objs[1], [objs[2], objs]):
            p.dump(v)
            q.dump(v)
        self.assertEqual(got.getvalue(), want.getvalue())
        got.seek(0)
        u = pickle.Unpickler(got)
        a = u.load()
        self.assertEqual(a, objs)
        self.assertIs(u.load(), a[1])
        c = u.load()
        self.assertIs(c[0], a[2])
        self.assertIs(c[1], a)

    def test_clear_memo_between_dumps(self):
        v = ["x", ["y"]]
        f = io.BytesIO()
        p = pickle.Pickler(f, 4)
        p.dump(v)
        first = f.getvalue()
        p.clear_memo()
        p.dump(v)
        self.assertEqual(f.getvalue(), first * 2)
        p.dump(v)
        self.assertNotEqual(f.getvalue(), first * 3)
        f.seek(0)
        u = pickle.Unpickler(f)
        self.assertEqual(u.load(), v)

    def test_memo_is_readable_after_a_dump(self):
        v = ["x", ("y", "z")]
        f = io.BytesIO()
        p = pickle.Pickler(f, 4)
        p.dump(v)
        memo = p.memo.copy()
        g = io.BytesIO()
        q = pickle._Pickler(g, 4)
        q.dump(v)
        self.assertEqual(len(memo), len(q.memo))
        self.assertEqual(sorted(i for i, _ in memo.values()),
                         sorted(i for i, _ in q.memo.values()))
        self.assertIn(id(v), memo)
        self.assertIs(memo[id(v)][1], v)
        h = io.BytesIO()
        primed2 = pickle._Pickler(h, 4)
        primed2.memo = dict(q.memo)
        primed2.dump(v)
        out = io.BytesIO()
        primed = pickle.Pickler(out, 4)
        primed.memo = p.memo
        primed.dump(v)
        self.assertEqual(out.getvalue(), h.getvalue())

    def test_instance_hooks_stay_in_charge(self):
        f = io.BytesIO()
        p = pickle.Pickler(f, 4)
        p.persistent_id = lambda obj: "pid" if type(obj) is Point else None
        p.dump([1, Point(1, 2)])
        f.seek(0)
        u = pickle.Unpickler(f)
        u.persistent_load = lambda pid: ("loaded", pid)
        self.assertEqual(u.load(), [1, ("loaded", "pid")])

        f = io.BytesIO()
        p = pickle.Pickler(f, 4)
        p.dispatch_table = {Tagged: tagged_reduce}
        p.dump([Tagged("a"), Point(1, 2), "plain"])
        got = pickle.loads(f.getvalue())
        self.assertEqual(got[0].tag, "via table a")
        self.assertEqual(got[1:], [Point(1, 2), "plain"])

        f = io.BytesIO()
        p = pickle.Pickler(f, 4)
        p.dispatch_table = copyreg.dispatch_table.copy()
        p.dump([Point(1, 2), {"k": "v"}])
        self.assertEqual(f.getvalue(), pickle.dumps([Point(1, 2), {"k": "v"}], 4))

        class Over(pickle.Pickler):
            def reducer_override(self, obj):
                if type(obj) is Point:
                    return (Tagged, ("override",))
                return NotImplemented

        f = io.BytesIO()
        Over(f, 4).dump([Point(1, 2), 5])
        got = pickle.loads(f.getvalue())
        self.assertEqual((got[0].tag, got[1]), ("override", 5))

    def test_forking_style_subclass(self):
        class Forking(pickle.Pickler):
            _extra = {}

            def __init__(self, *args):
                super().__init__(*args)
                self.dispatch_table = copyreg.dispatch_table.copy()
                self.dispatch_table.update(self._extra)

            @classmethod
            def dumps(cls, obj, protocol=None):
                buf = io.BytesIO()
                cls(buf, protocol).dump(obj)
                return buf.getbuffer()

        v = [Point(1, 2), {"k": (1, 2.5, "s")}, Slotted(1, 2)]
        for i in range(3):
            self.assertEqual(bytes(Forking.dumps(v)), pickle.dumps(v))
        Forking._extra[Tagged] = tagged_reduce
        got = pickle.loads(Forking.dumps([Tagged("t"), v]))
        self.assertEqual(got[0].tag, "via table t")
        self.assertEqual(got[1], v)
        Forking._extra[Point] = lambda p: (Tagged, ("point",))
        got = pickle.loads(Forking.dumps(v))
        self.assertEqual(got[0].tag, "point")

        class Persistent(Forking):
            def persistent_id(self, obj):
                return "p" if type(obj) is Slotted else None

        data = bytes(Persistent.dumps(v))
        u = pickle.Unpickler(io.BytesIO(data))
        u.persistent_load = lambda pid: pid
        self.assertEqual(u.load()[2], "p")

    def test_subclass_gains_a_hook_later(self):
        class Plain(pickle.Pickler):
            pass

        class Leaf(Plain):
            pass

        v = [Point(1, 2), "s"]
        for i in range(3):
            f = io.BytesIO()
            Leaf(f, 4).dump(v)
            self.assertEqual(f.getvalue(), pickle.dumps(v, 4))
        # A hook a base gains after dumps of its subclass ran natively.
        Plain.persistent_id = lambda self, obj: "pt" if type(obj) is Point else None
        f = io.BytesIO()
        Leaf(f, 4).dump(v)
        u = pickle.Unpickler(io.BytesIO(f.getvalue()))
        u.persistent_load = lambda pid: pid
        self.assertEqual(u.load(), ["pt", "s"])
        del Plain.persistent_id
        Leaf.reducer_override = lambda self, obj: (
            (Tagged, ("override",)) if type(obj) is Point else NotImplemented)
        f = io.BytesIO()
        Leaf(f, 5).dump(v)
        self.assertEqual(pickle.loads(f.getvalue())[0].tag, "override")

    def test_constructor_again_and_bad_arguments(self):
        f, g = io.BytesIO(), io.BytesIO()
        p = pickle.Pickler(f, 4)
        p.dump([1, 2])
        p.__init__(g, 5)
        p.dump([1, 2])
        self.assertEqual(f.getvalue(), pickle.dumps([1, 2], 4))
        self.assertEqual(g.getvalue(), pickle.dumps([1, 2], 5))
        self.assertRaises(ValueError, pickle.Pickler, f, pickle.HIGHEST_PROTOCOL + 1)
        self.assertRaises(TypeError, pickle.Pickler, object())
        self.assertRaises(ValueError, pickle.Pickler, f, 4, True, lambda b: None)
        for proto in (None, -1, 0, 2, 5):
            h = io.BytesIO()
            pickle.Pickler(h, proto).dump(("a", 1))
            want = pickle.DEFAULT_PROTOCOL if proto is None else proto
            want = pickle.HIGHEST_PROTOCOL if want < 0 else want
            self.assertEqual(h.getvalue(), pure_dumps(("a", 1), want))

    def test_pure_engine_after_native_dumps(self):
        # An object the native engine declines, on picklers that have and
        # haven't dumped natively: the pure engine's bytes either way.
        class Custom:
            def __reduce_ex__(self, proto):
                return (Tagged, ("custom %d" % proto,))

        v = ["shared", Custom()]
        f = io.BytesIO()
        pickle.Pickler(f, 4).dump(v)
        self.assertEqual(f.getvalue(), pure_dumps(v, 4))
        f, g = io.BytesIO(), io.BytesIO()
        p, q = pickle.Pickler(f, 4), pickle._Pickler(g, 4)
        shared = ["shared", 1.5]
        for obj in (shared, [shared, Custom()], [shared], shared):
            p.dump(obj)
            q.dump(obj)
            self.assertEqual(f.getvalue(), g.getvalue())
        f.seek(0)
        u = pickle.Unpickler(f)
        a, b, c, d = u.load(), u.load(), u.load(), u.load()
        self.assertIs(b[0], a)
        self.assertIs(c[0], a)
        self.assertIs(d, a)
        self.assertEqual(b[1].tag, "custom 4")

    def test_module_functions_are_builtins(self):
        for f in (pickle.dump, pickle.dumps, pickle.load, pickle.loads):
            self.assertTrue(repr(f).startswith("<built-in function "), repr(f))

        class Holder:
            dump = pickle.dump
            load = pickle.load

        h = Holder()
        f = io.BytesIO()
        h.dump([1, "a"], f)
        f.seek(0)
        self.assertEqual(h.load(f), [1, "a"])

    def test_fast_and_buffer_callback(self):
        f = io.BytesIO()
        p = pickle.Pickler(f, 4)
        p.fast = True
        v = ["a", "a"]
        p.dump(v)
        g = io.BytesIO()
        q = pickle._Pickler(g, 4)
        q.fast = True
        q.dump(v)
        self.assertEqual(f.getvalue(), g.getvalue())
        bufs = []
        f = io.BytesIO()
        pickle.dump(pickle.PickleBuffer(b"data"), f, 5, buffer_callback=bufs.append)
        self.assertEqual(len(bufs), 1)


class LoadTests(unittest.TestCase):
    def check_stream(self, values, proto, opener):
        data = b"".join(pickle.dumps(v, proto) for v in values)
        f = opener(data + b"trailing")
        for v in values:
            got = pickle.load(f)
            self.assertEqual(got, v)
            self.assertIs(type(got), type(v))
        self.assertEqual(f.read(), b"trailing")
        f = opener(data + b"trailing")
        for v in values:
            self.assertEqual(pickle.Unpickler(f).load(), v)
        self.assertEqual(f.read(), b"trailing")

    def test_bytesio_positions_and_subclasses(self):
        class Counting(io.BytesIO):
            reads = 0

            def read(self, n=-1):
                Counting.reads += 1
                return super().read(n)

        v = {"k": [1, 2.5, "s"], "t": (None, True)}
        data = pickle.dumps(v, 4)
        # A subclass's own `read` serves every byte.
        f = Counting(data * 2 + b"rest")
        self.assertEqual(pickle.load(f), v)
        self.assertGreater(Counting.reads, 0)
        before = Counting.reads
        self.assertEqual(pickle.Unpickler(f).load(), v)
        self.assertGreater(Counting.reads, before)
        self.assertEqual(f.read(), b"rest")
        # Positions: mid-buffer starts, the end, and past the end.
        f = io.BytesIO(b"junk" + data + data)
        f.seek(4)
        self.assertEqual(pickle.load(f), v)
        self.assertEqual(f.tell(), 4 + len(data))
        self.assertEqual(pickle.Unpickler(f).load(), v)
        self.assertEqual(f.tell(), 4 + 2 * len(data))
        self.assertRaises(EOFError, pickle.load, f)
        self.assertRaises(EOFError, pickle.Unpickler(f).load)
        f.seek(1000)
        self.assertRaises(EOFError, pickle.load, f)
        self.assertEqual(f.tell(), 1000)
        f.seek(4)
        self.assertEqual(pickle.load(f), v)
        f.close()
        self.assertRaises(ValueError, pickle.load, f)
        # A buffer that grows between loads, and one unpickler over two
        # files in turn.
        f = io.BytesIO()
        pickle.dump(v, f)
        f.seek(0)
        u = pickle.Unpickler(f)
        self.assertEqual(u.load(), v)
        end = f.tell()
        pickle.dump([v], f)
        f.seek(end)
        self.assertEqual(u.load(), [v])
        g = io.BytesIO(pickle.dumps("other"))
        u.__init__(g)
        self.assertEqual(u.load(), "other")
        self.assertEqual(g.tell(), len(g.getvalue()))
        self.assertEqual(f.tell(), len(f.getvalue()))
        # Not a pickle at all: two bytes are read, as by `read(2)`.
        f = io.BytesIO(b"xyz")
        self.assertRaises(pickle.UnpicklingError, pickle.load, f)

    def test_load_stops_at_the_pickles_end(self):
        for proto in range(pickle.HIGHEST_PROTOCOL + 1):
            values = values_for(proto)
            if proto < 4:
                # (The pure engine reads these: the long values once.)
                values = [v for v in values
                          if not isinstance(v, list) or len(repr(v)) < 1000]
            for opener in (io.BytesIO, OnlyRead,
                           lambda d: io.BufferedReader(io.BytesIO(d))):
                with self.subTest(proto=proto, opener=opener):
                    self.check_stream(values, proto, opener)

    def test_keyword_arguments(self):
        data = pickle.dumps(["a", b"b"], 4)
        self.assertEqual(pickle.load(io.BytesIO(data), fix_imports=False,
                                     encoding="latin-1", errors="replace"),
                         ["a", b"b"])
        self.assertEqual(pickle.load(file=io.BytesIO(data)), ["a", b"b"])
        with self.assertRaises(TypeError):
            pickle.load()
        with self.assertRaises((TypeError, AttributeError)):
            pickle.load(object())

    def test_truncated_and_empty(self):
        with self.assertRaises(EOFError):
            pickle.load(io.BytesIO(b""))
        data = pickle.dumps(list(range(100)), 4)
        for cut in (1, 2, 3, 5, 11, 12, len(data) // 2, len(data) - 1):
            with self.subTest(cut=cut):
                with self.assertRaises((EOFError, pickle.UnpicklingError)):
                    pickle.load(io.BytesIO(data[:cut]))
                with self.assertRaises((EOFError, pickle.UnpicklingError)):
                    pickle.Unpickler(OnlyRead(data[:cut])).load()
        with self.assertRaises(pickle.UnpicklingError):
            pickle.load(io.BytesIO(b"\x80\x04\x95\x02\x00\x00\x00\x00\x00\x00\x00x."))

    def test_frame_that_only_ends_in_the_stop_byte(self):
        # The frame before the large object ends in the int 46's byte.
        v = [1, 46, b"w" * BIG, {"after": 46}]
        data = pickle.dumps(v, 4)
        first = data.index(b"\x95")
        size = int.from_bytes(data[first + 1:first + 9], "little")
        self.assertEqual(data[first + 9 + size - 1], 0x2e)
        self.assertLess(first + 9 + size, len(data))
        for opener in (io.BytesIO, OnlyRead):
            f = opener(data + b"rest")
            self.assertEqual(pickle.load(f), v)
            self.assertEqual(f.read(), b"rest")
            f = opener(data + b"rest")
            self.assertEqual(pickle.Unpickler(f).load(), v)
            self.assertEqual(f.read(), b"rest")

    def test_unframed_streams(self):
        for data, want in (
            (b"\x80\x04K\x07.", 7),
            (b"\x80\x05N.", None),
            (b"\x80\x04\x88.", True),
            (b"\x80\x04].", []),
            (b"\x80\x04]\x94K\x01a.", [1]),
            (b"\x80\x04\x8c\x02ab\x94.", "ab"),
            (b"\x80\x04X\x02\x00\x00\x00ab\x94.", "ab"),
            (b"\x80\x04B\x02\x00\x00\x00ab\x94.", b"ab"),
            (b"\x80\x04M\x01\x02.", 513),
            (b"\x80\x04(K\x01K\x02t.", (1, 2)),
            (b"\x80\x02K\x05.", 5),
            (b"I5\n.", 5),
            (b"(lp0\nI1\naI2\na.", [1, 2]),
        ):
            for opener in (io.BytesIO, OnlyRead):
                with self.subTest(data=data, opener=opener):
                    f = opener(data + b"more")
                    self.assertEqual(pickle.load(f), want)
                    self.assertEqual(f.read(), b"more")
                    f = opener(data + b"more")
                    self.assertEqual(pickle.Unpickler(f).load(), want)
                    self.assertEqual(f.read(), b"more")

    def test_unpickler_memo_across_loads(self):
        shared = ["shared", Point(1, 2), Slotted("a", "b")]
        f = io.BytesIO()
        p = pickle._Pickler(f, 4)
        p.dump(shared)
        p.dump((shared, shared[1], shared[2]))
        p.dump(shared[0])
        for opener in (io.BytesIO, OnlyRead):
            u = pickle.Unpickler(opener(f.getvalue()))
            a = u.load()
            b = u.load()
            c = u.load()
            self.assertEqual(a, shared)
            self.assertIs(b[0], a)
            self.assertIs(b[1], a[1])
            self.assertIs(b[2], a[2])
            self.assertEqual(c, "shared")

    def test_unpickler_memo_attribute(self):
        v = ["x", ("y", "z"), Point(1, 2)]
        data = pickle.dumps(v, 4)
        u = pickle.Unpickler(io.BytesIO(data))
        got = u.load()
        w = pickle._Unpickler(io.BytesIO(data))
        want = w.load()
        memo = u.memo.copy()
        self.assertEqual(sorted(memo), sorted(w.memo))
        self.assertIs(memo[0], got)
        for k in w.memo:
            self.assertIs(type(memo[k]), type(w.memo[k]))
            self.assertEqual(memo[k], w.memo[k])
        u.memo = {}
        self.assertEqual(u.memo.copy(), {})
        u2 = pickle.Unpickler(io.BytesIO(pickle.dumps((1, "two"), 4)))
        u2.memo = {0: "primed"}
        self.assertEqual(u2.load(), (1, "two"))

    def test_find_class_and_subclasses(self):
        data = pickle.dumps([Point(1, 2), "s"], 4)

        class Renaming(pickle.Unpickler):
            def find_class(self, module, name):
                if name == "Point":
                    return Tagged
                return super().find_class(module, name)

        got = Renaming(io.BytesIO(data)).load()
        self.assertIs(type(got[0]), Tagged)

    def test_disk_files_keep_their_position(self):
        with tempfile.TemporaryDirectory() as d:
            path = os.path.join(d, "many.pickle")
            for proto in range(pickle.HIGHEST_PROTOCOL + 1):
                values = values_for(proto)
                ends = []
                with open(path, "wb") as f:
                    for value in values:
                        pickle.dump(value, f, proto)
                        ends.append(f.tell())
                        f.write(b"a line\nmore")
                for mode, buffering in (("rb", -1), ("r+b", -1), ("rb", 0),
                                        ("rb", 16), ("rb", 1 << 16)):
                    with self.subTest(proto=proto, mode=mode,
                                      buffering=buffering):
                        with open(path, mode, buffering=buffering) as f:
                            for value, end in zip(values, ends):
                                back = pickle.load(f)
                                self.assertEqual(type(back), type(value))
                                self.assertEqual(back, value)
                                self.assertEqual(f.tell(), end)
                                self.assertEqual(f.readline(), b"a line\n")
                                self.assertEqual(f.read(4), b"more")
                            self.assertEqual(f.read(), b"")
                            self.assertRaises(EOFError, pickle.load, f)
                with open(path, "rb") as f:
                    for value, end in zip(values, ends):
                        self.assertEqual(pickle.Unpickler(f).load(), value)
                        self.assertEqual(f.tell(), end)
                        self.assertEqual(f.peek(6)[:6], b"a line")
                        f.seek(end + 11)
                # A pickle cut short leaves the file at its end.
                with open(path, "r+b") as f:
                    f.truncate(ends[-1] - 1)
                    f.seek(ends[-2] + 11)
                    with self.assertRaises((EOFError, pickle.UnpicklingError)):
                        pickle.load(f)

    def test_pipes_are_read_no_further_than_the_pickle(self):
        r, w = os.pipe()
        value = {"k": [1, 2.5, "text", b"bytes", (None, True)], "p": Point(1, 2)}
        with open(r, "rb") as rf, open(w, "wb") as wf:
            for proto in range(pickle.HIGHEST_PROTOCOL + 1):
                # (Nothing follows the pickle yet: a read past its end
                # would wait forever.)
                pickle.dump(value, wf, proto)
                wf.flush()
                self.assertEqual(pickle.load(rf), value)
                pickle.dump(value, wf, proto)
                wf.write(b"x")
                wf.flush()
                self.assertEqual(pickle.Unpickler(rf).load(), value)
                self.assertEqual(rf.read(1), b"x")
            # A pickle that arrives in pieces.
            data = pickle.dumps(list(range(3000)), 2)

            def feed():
                for i in range(0, len(data), 1000):
                    wf.write(data[i:i + 1000])
                    wf.flush()

            t = threading.Thread(target=feed)
            t.start()
            try:
                self.assertEqual(pickle.load(rf), list(range(3000)))
            finally:
                t.join()

    def test_find_class_follows_the_loaded_protocol(self):
        # A dotted name resolves only once the unpickler has loaded a
        # stream of protocol 4 or later.
        for proto, dotted in ((2, False), (3, False), (4, True), (5, True)):
            u = pickle.Unpickler(io.BytesIO(pickle.dumps([1, "a"], proto)))
            with self.assertRaises(AttributeError):
                u.find_class("builtins", "str.upper")
            self.assertEqual(u.load(), [1, "a"])
            if dotted:
                self.assertIs(u.find_class("builtins", "str.upper"), str.upper)
            else:
                with self.assertRaises(AttributeError):
                    u.find_class("builtins", "str.upper")
            self.assertIs(u.find_class("builtins", "str"), str)

    def test_reentrant_calls_are_refused(self):
        class Again:
            def __init__(self, data):
                self.f = io.BytesIO(data)
                self.u = None
                self.errors = []

            def read(self, n=-1):
                if self.u is not None:
                    u, self.u = self.u, None
                    try:
                        u.load()
                    except RuntimeError as e:
                        self.errors.append(str(e))
                return self.f.read(n)

            def readline(self):
                return self.f.readline()

        a = Again(pickle.dumps([1, 2], 4))
        u = pickle.Unpickler(a)
        a.u = u
        self.assertEqual(u.load(), [1, 2])
        self.assertEqual(len(a.errors), 1)

    def test_many_round_trips(self):
        # Long enough for the lanes' Python halves to be compiled.
        v = {"name": "n", "items": [1, 2.5, "three", (4, 5)], "p": Point(1, 2)}
        want = pickle.dumps(v)
        for i in range(3000):
            f = io.BytesIO()
            pickle.dump(v, f)
            self.assertEqual(f.getvalue(), want)
            f.seek(0)
            self.assertEqual(pickle.load(f), v)
            f = io.BytesIO()
            pickle.Pickler(f).dump(v)
            f.seek(0)
            self.assertEqual(pickle.Unpickler(f).load(), v)


if __name__ == "__main__":
    unittest.main()
