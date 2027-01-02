"""One Pickler that dumps many times, and one Unpickler that loads many times.

A pickler's memo lives on from dump to dump, so that a later pickle refers to
what an earlier one held; an unpickler's lives on in the same way.
"""

import copyreg
import gc
import io
import os
import pickle
import tempfile
import unittest
import weakref

PROTOCOLS = range(pickle.HIGHEST_PROTOCOL + 1)


class Point:
    def __init__(self, x, y):
        self.x = x
        self.y = y

    def __eq__(self, other):
        return type(other) is type(self) and vars(other) == vars(self)

    __hash__ = None


class Watcher:
    """Looks at the memo of the pickler that pickles it."""

    pickler = None

    def __reduce__(self):
        self.pickler.memo.copy()
        return (str, ("watched",))


class Fails:
    def __reduce__(self):
        raise LookupError("not this one")


def values():
    shared = ["shared", 1.5, b"raw"]
    point = Point(shared, "name")
    loop = []
    loop.append(loop)
    return [
        1,
        "text",
        "text",
        "x",
        shared,
        (shared, "text"),
        {"key": shared, "text": "text"},
        point,
        [point, Point(3, shared)],
        Point,
        frozenset(["one"]),
        "latin1",
        None,
        True,
        10**30,
        bytearray(b"mutable"),
        [shared, [shared], point],
        (),
        ("a", ("b", ("c", ("d", "text")))),
        list(range(40)),
        {str(i): i for i in range(30)},
        loop,
        len,
        list.append,
        shared,
    ]


def dump_all(cls, protocol, objs, between=lambda p: None):
    out = io.BytesIO()
    p = cls(out, protocol)
    ends = []
    for obj in objs:
        p.dump(obj)
        ends.append(out.tell())
        between(p)
    return out.getvalue(), ends


class ReusedPickler(unittest.TestCase):
    def test_bytes_are_those_of_the_python_pickler(self):
        for protocol in PROTOCOLS:
            with self.subTest(protocol=protocol):
                objs = values()
                native, ends = dump_all(pickle.Pickler, protocol, objs)
                python, python_ends = dump_all(pickle._Pickler, protocol, objs)
                self.assertEqual(ends, python_ends)
                self.assertEqual(native, python)

    def test_one_unpickler_reads_them_all(self):
        for protocol in PROTOCOLS:
            for cls in (pickle.Unpickler, pickle._Unpickler):
                with self.subTest(protocol=protocol, cls=cls.__name__):
                    objs = values()
                    data, _ = dump_all(pickle.Pickler, protocol, objs)
                    u = cls(io.BytesIO(data))
                    back = [u.load() for _ in objs]
                    self.assertEqual(back[:21], objs[:21])
                    self.assertIs(back[21][0], back[21])
                    self.assertEqual(back[22:], objs[22:])
                    # What was one object is one object again.
                    shared = back[4]
                    self.assertIs(back[5][0], shared)
                    self.assertIs(back[6]["key"], shared)
                    self.assertIs(back[7].x, shared)
                    self.assertIs(back[8][0], back[7])
                    self.assertIs(back[8][1].y, shared)
                    self.assertIs(back[16][1][0], shared)
                    self.assertIs(back[-1], shared)
                    self.assertRaises(EOFError, u.load)

    def test_a_repeat_is_a_reference(self):
        for protocol in PROTOCOLS:
            obj = ["a long enough list", list(range(100))]
            _, ends = dump_all(pickle.Pickler, protocol, [obj] * 5)
            sizes = [b - a for a, b in zip([0] + ends, ends)]
            self.assertGreater(sizes[0], 100)
            for size in sizes[1:]:
                self.assertLess(size, 20)

    def test_many_dumps(self):
        for protocol in (0, 2, 5):
            objs = []
            for i in range(300):
                objs.append(Point(i, "p%d" % i))
                objs.append((i, objs[i // 2], "common"))
            data, _ = dump_all(pickle.Pickler, protocol, objs)
            self.assertEqual(data, dump_all(pickle._Pickler, protocol, objs)[0])
            u = pickle.Unpickler(io.BytesIO(data))
            back = [u.load() for _ in objs]
            self.assertEqual(back, objs)
            for i in range(1, 600, 2):
                self.assertIs(back[i][1], back[(i // 2) // 2])

    def test_clear_memo_between(self):
        for protocol in PROTOCOLS:
            shared = ["shared"]
            objs = [shared, (shared, "s"), Point(shared, 1)] * 3
            clear = lambda p: p.clear_memo()
            data, _ = dump_all(pickle.Pickler, protocol, objs, clear)
            self.assertEqual(
                data, dump_all(pickle._Pickler, protocol, objs, clear)[0]
            )
            # Each stands on its own.
            f = io.BytesIO(data)
            for obj in objs:
                self.assertEqual(pickle.load(f), obj)

    def test_memo_read_between(self):
        for protocol in PROTOCOLS:
            shared = ["shared"]
            objs = [shared, (shared, "s"), Point(shared, 1), shared]
            sizes = []

            def look(p):
                sizes.append(len(p.memo.copy()))

            data, _ = dump_all(pickle.Pickler, protocol, objs, look)
            native, sizes = sizes, []

            def look(p):
                sizes.append(len(p.memo.copy()))

            self.assertEqual(
                data, dump_all(pickle._Pickler, protocol, objs, look)[0]
            )
            self.assertEqual(native, sizes)

    def test_memo_given_to_another(self):
        shared = ["shared", "text"]
        first = io.BytesIO()
        # (Protocol 2 names each slot it stores to.)
        p = pickle.Pickler(first, 2)
        p.dump(shared)
        p.dump([shared, "more"])
        second = io.BytesIO()
        q = pickle.Pickler(second, 2)
        q.memo = p.memo
        q.dump((shared, "more"))
        q.dump((shared, "again"))
        u = pickle.Unpickler(io.BytesIO(first.getvalue()))
        one = u.load()
        self.assertEqual(u.load(), [one, "more"])
        v = pickle.Unpickler(io.BytesIO(second.getvalue()))
        v.memo = u.memo
        self.assertIs(v.load()[0], one)
        got = v.load()
        self.assertIs(got[0], one)
        self.assertEqual(got[1], "again")

    def test_a_reduction_that_reads_the_memo(self):
        for cls in (pickle.Pickler, pickle._Pickler):
            out = io.BytesIO()
            p = cls(out, 4)
            Watcher.pickler = p
            for obj in (["one"], [Watcher(), "two"], Watcher(), ["three"]):
                p.dump(obj)
            Watcher.pickler = None
            if cls is pickle.Pickler:
                data = out.getvalue()
        self.assertEqual(data, out.getvalue())
        u = pickle.Unpickler(io.BytesIO(data))
        self.assertEqual(
            [u.load() for _ in range(4)],
            [["one"], ["watched", "two"], "watched", ["three"]],
        )

    def test_a_dump_that_fails(self):
        for protocol in PROTOCOLS:
            out = io.BytesIO()
            p = pickle.Pickler(out, protocol)
            shared = ["shared"]
            p.dump(shared)
            with self.assertRaises(LookupError):
                p.dump(["new", Fails()])
            p.clear_memo()
            at = out.tell()
            p.dump((shared, "after"))
            p.dump(shared)
            u = pickle.Unpickler(io.BytesIO(out.getvalue()[at:]))
            back = u.load()
            self.assertEqual(back, (["shared"], "after"))
            self.assertIs(u.load(), back[0])

    def test_objects_that_change_between(self):
        out = io.BytesIO()
        p = pickle.Pickler(out)
        items = [1]
        p.dump(items)
        items.append(2)
        p.dump(items)
        p.dump({"items": items, "len": len(items)})
        u = pickle.Unpickler(io.BytesIO(out.getvalue()))
        self.assertEqual(u.load(), [1])
        self.assertEqual(u.load(), [1])
        self.assertEqual(u.load(), {"items": [1], "len": 2})

    def test_objects_that_die_between(self):
        # A memo keeps its objects, so no address is used again.
        out = io.BytesIO()
        p = pickle.Pickler(out)
        for i in range(200):
            p.dump([i, [i]])
        u = pickle.Unpickler(io.BytesIO(out.getvalue()))
        for i in range(200):
            self.assertEqual(u.load(), [i, [i]])

    def test_dispatch_table_and_persistent_ids(self):
        def reduce_point(p):
            return (Point, (p.x, "via the table"))

        out = io.BytesIO()
        p = pickle.Pickler(out)
        p.dispatch_table = copyreg.dispatch_table.copy()
        p.dispatch_table[Point] = reduce_point
        point = Point(1, 2)
        for obj in (point, [point], Point(5, 6)):
            p.dump(obj)
        u = pickle.Unpickler(io.BytesIO(out.getvalue()))
        first = u.load()
        self.assertEqual(first, Point(1, "via the table"))
        self.assertIs(u.load()[0], first)
        self.assertEqual(u.load(), Point(5, "via the table"))

        class Ids(pickle.Pickler):
            def persistent_id(self, obj):
                return "the point" if obj is point else None

        class Named(pickle.Unpickler):
            def persistent_load(self, pid):
                return pid.upper()

        out = io.BytesIO()
        p = Ids(out)
        for obj in ([point], "plain", [point, "plain"]):
            p.dump(obj)
        u = Named(io.BytesIO(out.getvalue()))
        self.assertEqual(
            [u.load() for _ in range(3)],
            [["THE POINT"], "plain", ["THE POINT", "plain"]],
        )

    def test_a_pickler_is_collected(self):
        class File(io.BytesIO):
            pass

        f = File()
        p = pickle.Pickler(f)
        f.owner = p
        for i in range(5):
            p.dump([i, "s%d" % i])
        gone = weakref.ref(f)
        del f, p
        gc.collect()
        self.assertIsNone(gone())


class ReusedUnpickler(unittest.TestCase):
    def test_pickles_apart(self):
        # Each made by a pickler of its own: slots are used again.
        for protocol in PROTOCOLS:
            objs = [[i, "t%d" % i, ("a", i), Point(i, "p")] for i in range(60)]
            data = b"".join(pickle.dumps(o, protocol) for o in objs)
            u = pickle.Unpickler(io.BytesIO(data))
            self.assertEqual([u.load() for _ in objs], objs)
            self.assertRaises(EOFError, u.load)

    def test_from_a_file_and_a_reader(self):
        objs = [[i, "t%d" % i, Point(i, b"p" * 50)] for i in range(200)]
        data = b"".join(pickle.dumps(o) for o in objs)

        class Reader:
            def __init__(self):
                self.f = io.BytesIO(data)

            def read(self, n):
                return self.f.read(n)

            def readline(self):
                return self.f.readline()

        u = pickle.Unpickler(Reader())
        self.assertEqual([u.load() for _ in objs], objs)
        with tempfile.TemporaryDirectory() as d:
            name = os.path.join(d, "many")
            with open(name, "wb") as f:
                p = pickle.Pickler(f)
                for o in objs:
                    p.dump(o)
            with open(name, "rb") as f:
                u = pickle.Unpickler(f)
                self.assertEqual([u.load() for _ in objs], objs)

    def test_memo_between(self):
        data, _ = dump_all(pickle.Pickler, 4, [["one"], "two", ["three"]])
        u = pickle.Unpickler(io.BytesIO(data))
        one = u.load()
        self.assertIs(u.memo.copy()[0], one)
        u.load()
        memo = u.memo.copy()
        self.assertIs(memo[0], one)
        self.assertEqual(sorted(memo), list(range(len(memo))))
        self.assertEqual(u.load(), ["three"])
        self.assertGreater(len(u.memo.copy()), len(memo))

    def test_a_load_that_fails(self):
        good = pickle.dumps(["good", 1])
        for bad in (b"\x80\x04h\x63.", b"\x80\x04cno\nsuch\n."):
            u = pickle.Unpickler(io.BytesIO(good + bad + good))
            self.assertEqual(u.load(), ["good", 1])
            with self.assertRaises(
                (pickle.UnpicklingError, ImportError, EOFError, KeyError)
            ):
                u.load()

    def test_a_missing_slot(self):
        u = pickle.Unpickler(io.BytesIO(b"\x80\x04h\x05."))
        with self.assertRaisesRegex(pickle.UnpicklingError, "Memo value not found"):
            u.load()

    def test_a_low_slot_written_again(self):
        # BINPUT 0 in each pickle, by protocol 2's numbering.
        data = b"\x80\x02]q\x00K\x01a." + b"\x80\x02]q\x00K\x02a." + b"\x80\x02h\x00."
        u = pickle.Unpickler(io.BytesIO(data))
        self.assertEqual(u.load(), [1])
        two = u.load()
        self.assertEqual(two, [2])
        self.assertIs(u.load(), two)


class Builtins(unittest.TestCase):
    def test_pickling_native_functions(self):
        for obj in (len, print, str.upper, dict.fromkeys, [].append, iter([1, 2])):
            for protocol in PROTOCOLS:
                back = pickle.loads(pickle.dumps(obj, protocol))
                self.assertIs(type(back), type(obj))
        self.assertIs(pickle.loads(pickle.dumps(len)), len)

    def test_the_module_a_function_is_bound_to(self):
        import builtins

        for _ in range(3):
            self.assertIs(len.__self__, builtins)
            self.assertIs(print.__self__, builtins)
        self.assertEqual([].append.__self__, [])


if __name__ == "__main__":
    unittest.main()
