"""Native paths for standard library methods and their fallbacks.

Sequences compared with themselves, memoryview slices, bound native
methods, math and unicodedata fast halves, the operator module's
natives, chain loops, deque and OrderedDict methods, datetime reprs and
ISO calendars, timezone equality, contextvars lookups, array decoding,
and stat.filemode, each checked warm against CPython's answers.
"""

import math
import sys
import unicodedata
import unittest

HOT = 3000
HOT_SMALL = 2000


class SelfCompareTest(unittest.TestCase):
    def test_tuple_and_list_against_themselves(self):
        nan = float("nan")

        class Loud:
            calls = 0

            def __eq__(self, other):
                Loud.calls += 1
                return False

            __hash__ = object.__hash__

        cases = [(), (1, 2, 3), (nan,), (nan, "x", None), (Loud(),), tuple(range(10))]
        for _ in range(HOT_SMALL // 100):
            for t in cases:
                lst = list(t)
                for a in (t, lst):
                    self.assertTrue(a == a)
                    self.assertFalse(a != a)
                    self.assertFalse(a < a)
                    self.assertTrue(a <= a)
                    self.assertFalse(a > a)
                    self.assertTrue(a >= a)
        self.assertEqual(Loud.calls, 0)
        t = (nan,)
        self.assertFalse(t == (nan + 0,) and nan != nan)
        self.assertNotEqual((float("nan"),), (float("nan"),))
        self.assertEqual([Loud()] == [Loud()], False)

    def test_list_mutated_is_still_itself(self):
        a = [1, 2]
        b = a
        a.append(3)
        self.assertTrue(a == b)
        self.assertEqual(a, [1, 2, 3])


class BoundNativeMethodTest(unittest.TestCase):
    def test_bound_native_method_of_subclass_instance(self):
        import random

        class R(random.Random):
            pass

        def read(r):
            m = r.random
            return m

        r = R(7)
        ref = random.Random(7)
        for _ in range(HOT_SMALL):
            m = read(r)
            self.assertIs(m.__self__, r)
            self.assertEqual(m(), ref.random())
        # An instance attribute shadows the method.
        r.random = lambda: 42.0
        self.assertEqual(read(r)(), 42.0)
        del r.random
        self.assertIs(read(r).__self__, r)
        # The class overriding it later.
        R.random = lambda self: -1.0
        self.assertEqual(read(r)(), -1.0)
        del R.random
        self.assertIs(read(r).__self__, r)
        # Another subclass at the same site.
        class S(random.Random):
            def random(self):
                return 7.0

        for _ in range(HOT_SMALL // 10):
            self.assertEqual(read(S(1))(), 7.0)
            self.assertIs(read(r).__self__, r)

    def test_gauss_sequence(self):
        import random

        a = random.Random(12345)
        out = [a.gauss(0.0, 1.0) for _ in range(HOT_SMALL)]
        b = random.Random(12345)
        self.assertEqual(out, [b.gauss(0.0, 1.0) for _ in range(HOT_SMALL)])
        self.assertTrue(all(isinstance(x, float) for x in out))


class MemoryviewSliceTest(unittest.TestCase):
    def test_plain_slices(self):
        data = bytes(range(64))
        ba = bytearray(data)
        for src in (data, ba):
            mv = memoryview(src)
            for _ in range(HOT_SMALL // 100):
                for i, j in ((5, 20), (0, 64), (10, 10), (-5, None), (None, 3), (60, 100), (30, 2)):
                    sub = mv[i:j]
                    self.assertEqual(sub.tobytes(), bytes(src[i:j]))
                    self.assertEqual(len(sub), len(src[i:j]))
                    self.assertEqual(sub.format, "B")
                    self.assertEqual(sub.itemsize, 1)
                    self.assertEqual(sub.shape, (len(src[i:j]),))
                    self.assertEqual(sub.strides, (1,))
                    self.assertEqual(sub.readonly, mv.readonly)
                    self.assertIs(sub.obj, src)
                    self.assertEqual(sub[1:3].tobytes(), bytes(src[i:j])[1:3])
            mv.release()

    def test_bytearray_exports(self):
        ba = bytearray(b"abcdefgh")
        mv = memoryview(ba)
        sub = mv[2:5]
        with self.assertRaises(BufferError):
            ba.append(1)
        mv.release()
        with self.assertRaises(BufferError):
            ba.append(1)
        sub.release()
        ba.append(1)
        self.assertEqual(ba, b"abcdefgh\x01")
        mv = memoryview(ba)
        subs = [mv[k : k + 2] for k in range(4)]
        mv.release()
        del subs
        ba.extend(b"z")
        self.assertEqual(ba[-1:], b"z")

    def test_writes_through_slices(self):
        ba = bytearray(10)
        mv = memoryview(ba)
        mv[2:5][1:2] = b"x"
        self.assertEqual(ba[3:4], b"x")
        mv.release()

    def test_cast_and_released(self):
        data = bytes(range(32))
        mv = memoryview(data).cast("I")
        self.assertEqual(mv[1:3].tolist(), memoryview(data[4:12]).cast("I").tolist())
        m2 = memoryview(data)
        s = m2[1:4]
        m2.release()
        self.assertEqual(s.tobytes(), data[1:4])
        with self.assertRaises(ValueError):
            m2[1:2]


class MathFastHalvesTest(unittest.TestCase):
    def test_trunc(self):
        def f(x):
            return math.trunc(x)

        for _ in range(HOT):
            self.assertEqual(f(3.7), 3)
            self.assertEqual(f(-3.7), -3)
            self.assertEqual(f(5), 5)
            self.assertIs(type(f(2.5)), int)
        self.assertEqual(f(1e300), int(1e300))
        self.assertEqual(f(True), 1)
        with self.assertRaises(ValueError):
            f(float("nan"))
        with self.assertRaises(OverflowError):
            f(float("inf"))

    def test_logs_and_trig(self):
        def g(x):
            return (math.log2(x), math.log10(x), math.tan(x), math.atan(x), math.isinf(x))

        for _ in range(HOT):
            self.assertEqual(g(8), (3.0, math.log10(8), math.tan(8), math.atan(8), False))
            self.assertEqual(g(1000.0)[1], 3.0)
        self.assertEqual(g(2 ** 80)[0], 80.0)
        with self.assertRaises(ValueError):
            g(0)
        with self.assertRaises(ValueError):
            g(-1.0)
        self.assertTrue(math.isnan(math.atan(float("nan"))))
        self.assertEqual(math.atan(float("inf")), math.pi / 2)
        self.assertTrue(math.isinf(float("-inf")))
        with self.assertRaises(ValueError):
            math.tan(float("inf"))
        with self.assertRaises(ValueError):
            math.log2(float("-inf"))
        self.assertEqual(math.log10(float("inf")), float("inf"))


class UnicodedataCharTest(unittest.TestCase):
    def test_category(self):
        def cat(c):
            return unicodedata.category(c)

        for _ in range(HOT):
            self.assertEqual(cat("a"), "Ll")
            self.assertEqual(cat("A"), "Lu")
            self.assertEqual(cat("\u00e9"), "Ll")
            self.assertEqual(cat("\u20ac"), "Sc")
            self.assertEqual(cat("\U0001f600"), "So")
        for bad in ("", "ab", "\u00e9a"):
            with self.assertRaises(TypeError):
                cat(bad)
        with self.assertRaises(TypeError):
            cat(1)

    def test_other_lookups(self):
        for _ in range(HOT // 10):
            self.assertEqual(unicodedata.bidirectional("a"), "L")
            self.assertEqual(unicodedata.east_asian_width("a"), "Na")
            self.assertEqual(unicodedata.decimal("7"), 7)
            self.assertEqual(unicodedata.name("a"), "LATIN SMALL LETTER A")


class OperatorNativesTest(unittest.TestCase):
    def test_index_getitem_and_friends(self):
        import operator

        class I:
            def __index__(self):
                return 7

        class Sub(int):
            pass

        for _ in range(HOT):
            self.assertEqual(operator.index(5), 5)
            self.assertIs(type(operator.index(True)), int)
            self.assertEqual(operator.index(True), 1)
            self.assertEqual(operator.index(I()), 7)
            self.assertEqual(operator.getitem([1, 2, 3], -1), 3)
            self.assertEqual(operator.getitem({"a": 1}, "a"), 1)
            self.assertTrue(operator.contains({1, 2}, 2))
            self.assertTrue(operator.is_none(None))
            self.assertTrue(operator.is_not_none(0))
            self.assertEqual(operator.abs(-3), 3)
        s = Sub(4)
        self.assertIs(type(operator.index(s)), int)
        self.assertEqual(operator.index(s), 4)
        with self.assertRaises(TypeError):
            operator.index(1.5)
        with self.assertRaises(KeyError):
            operator.getitem({}, "x")
        with self.assertRaises(IndexError):
            operator.getitem([], 0)
        d = {}
        operator.setitem(d, "k", 1)
        self.assertEqual(d, {"k": 1})
        operator.delitem(d, "k")
        self.assertEqual(d, {})

        class Bad:
            def __index__(self):
                return 1.0

        with self.assertRaises(TypeError):
            operator.index(Bad())

        class Warn:
            def __index__(self):
                return True

        import warnings

        with warnings.catch_warnings(record=True) as w:
            warnings.simplefilter("always")
            self.assertIs(type(operator.index(Warn())), int)
        self.assertTrue(any(issubclass(x.category, DeprecationWarning) for x in w))


class ChainLoopTest(unittest.TestCase):
    def test_chain_loops(self):
        from itertools import chain

        small = [1, "a", 2.5]
        for _ in range(HOT):
            out = []
            for x in chain(small, (), (3, 4), [], range(2), small):
                out.append(x)
            self.assertEqual(out, [1, "a", 2.5, 3, 4, 0, 1, 1, "a", 2.5])
        total = 0
        for x in chain(list(range(1000)), tuple(range(5))):
            total += x
        self.assertEqual(total, 499500 + 10)

    def test_chain_with_dying_items(self):
        from itertools import chain

        log = []

        class D:
            def __init__(self, n):
                self.n = n

            def __del__(self):
                log.append(self.n)

        for _ in range(50):
            seen = [x.n for x in chain([D(1), D(2)], [D(3)])]
            self.assertEqual(seen, [1, 2, 3])
        self.assertEqual(sorted(set(log)), [1, 2, 3])


class DequeNativeMethodsTest(unittest.TestCase):
    def test_methods(self):
        from collections import deque

        for _ in range(HOT // 10):
            d = deque(range(10))
            d.popleft()
            self.assertEqual(d.index(5), 4)
            d.remove(5)
            self.assertNotIn(5, d)
            d.insert(0, 99)
            d.insert(-1, 98)
            d.insert(100, 97)
            self.assertEqual(list(d), [99, 1, 2, 3, 4, 6, 7, 8, 98, 9, 97])
            d.reverse()
            self.assertEqual(d[0], 97)
            d.clear()
            self.assertEqual(len(d), 0)
        d = deque([1, 2])
        with self.assertRaises(ValueError):
            d.index(3)
        with self.assertRaises(ValueError):
            d.remove(3)
        b = deque([1], maxlen=1)
        with self.assertRaises(IndexError):
            b.insert(0, 2)
        self.assertEqual(deque("abcab").index("b", 2), 4)

        class E:
            def __eq__(self, other):
                return other == 3

        d = deque([1, 2, 3])
        self.assertEqual(d.index(E()), 2)
        it = iter(d)
        d.reverse()
        self.assertEqual(next(it), 3)
        it = iter(d)
        d.remove(2)
        with self.assertRaises(RuntimeError):
            next(it)


class DatetimeReprTest(unittest.TestCase):
    def test_reprs(self):
        import datetime as D

        for _ in range(HOT // 10):
            self.assertEqual(repr(D.date(2024, 5, 17)), "datetime.date(2024, 5, 17)")
            self.assertEqual(
                repr(D.datetime(2024, 5, 17, 10, 30)), "datetime.datetime(2024, 5, 17, 10, 30)"
            )
            self.assertEqual(
                repr(D.datetime(2024, 5, 17, 0, 0, 0, 5)),
                "datetime.datetime(2024, 5, 17, 0, 0, 0, 5)",
            )
            self.assertEqual(
                repr(D.datetime(2024, 5, 17, 1, 2, 3, fold=1)),
                "datetime.datetime(2024, 5, 17, 1, 2, 3, fold=1)",
            )
            self.assertEqual(
                repr(D.datetime(2024, 5, 17, tzinfo=D.timezone.utc)),
                "datetime.datetime(2024, 5, 17, 0, 0, tzinfo=datetime.timezone.utc)",
            )
            self.assertEqual(repr(D.timedelta(0)), "datetime.timedelta(0)")
            self.assertEqual(
                repr(D.timedelta(-1, 5, 7)),
                "datetime.timedelta(days=-1, seconds=5, microseconds=7)",
            )
            self.assertEqual(str(D.timedelta(1, 3723)), "1 day, 1:02:03")
            self.assertEqual(str(D.timedelta(-2, 59, 10)), "-2 days, 0:00:59.000010")
            self.assertEqual(str(D.timedelta(0)), "0:00:00")
            self.assertEqual(str(D.timedelta(days=-1)), "-1 day, 0:00:00")

        class MyDate(D.date):
            pass

        self.assertTrue(repr(MyDate(2024, 1, 2)).endswith("MyDate(2024, 1, 2)"))

    def test_timezone_eq_hash(self):
        import datetime as D

        a = D.timezone(D.timedelta(hours=2))
        b = D.timezone(D.timedelta(hours=2), "named")
        for _ in range(HOT // 10):
            self.assertTrue(a == b)
            self.assertFalse(a != b)
            self.assertFalse(a == D.timezone.utc)
            self.assertEqual(hash(a), hash(b))
            self.assertEqual(hash(D.timezone.utc), hash(D.timedelta(0)))
            self.assertFalse(a == 5)
            self.assertEqual({a: 1}[b], 1)


class OrderedDictNativeMethodsTest(unittest.TestCase):
    def test_eq_ne_setdefault(self):
        from collections import OrderedDict as OD

        a = OD([(1, "a"), ("k", [1])])
        b = OD([(1, "a"), ("k", [1])])
        c = OD([("k", [1]), (1, "a")])
        for _ in range(HOT // 10):
            self.assertTrue(a == b)
            self.assertFalse(a != b)
            self.assertFalse(a == c)
            self.assertTrue(a != c)
            self.assertTrue(a == {"k": [1], 1: "a"})
            self.assertFalse(a == {"k": [2], 1: "a"})
            self.assertFalse(a == [1])
            self.assertTrue(a != 3)
            self.assertEqual(a.setdefault(1, "z"), "a")
        d = OD()
        self.assertIsNone(d.setdefault("x"))
        self.assertEqual(d.setdefault("y", default=5), 5)
        self.assertEqual(list(d.items()), [("x", None), ("y", 5)])
        self.assertIs(OD.__eq__(a, 3), NotImplemented)
        with self.assertRaises(TypeError):
            d.setdefault([], 1)

        class Sub(OD):
            stored = []

            def __setitem__(self, k, v):
                self.stored.append(k)
                super().__setitem__(k, v)

        s = Sub()
        s.setdefault("q", 1)
        self.assertEqual(Sub.stored, ["q"])
        self.assertTrue(s == OD(q=1))
        self.assertFalse(s != OD(q=1))
        self.assertTrue(OD(q=1) == s)

        class Weird:
            def __eq__(self, other):
                raise ZeroDivisionError

            __hash__ = object.__hash__

        w = Weird()
        x, y = OD(v=w), OD(v=Weird())
        with self.assertRaises(ZeroDivisionError):
            x == y


class ContextLookupTest(unittest.TestCase):
    def test_lookups(self):
        import contextvars

        v = contextvars.ContextVar("v")
        w = contextvars.ContextVar("w")
        v.set(5)
        ctx = contextvars.copy_context()
        for _ in range(HOT // 10):
            self.assertIn(v, ctx)
            self.assertNotIn(w, ctx)
            self.assertEqual(ctx[v], 5)
            self.assertEqual(ctx.get(v), 5)
            self.assertIsNone(ctx.get(w))
            self.assertEqual(ctx.get(w, 7), 7)
        with self.assertRaises(KeyError):
            ctx[w]
        for bad in ("ctx.get(1)", "ctx[1]", "1 in ctx", "ctx.get()", "ctx.get(v, 1, 2)"):
            with self.assertRaises(TypeError):
                eval(bad)
        with self.assertRaisesRegex(TypeError, "a ContextVar key was expected, got 'x'"):
            ctx.get("x")

    def test_replaced_contains(self):
        import contextvars

        v = contextvars.ContextVar("v2")
        ctx = contextvars.copy_context()
        Context = type(ctx)
        if Context.__module__ != "contextvars" or not hasattr(Context, "__dict__"):
            self.skipTest("C type")
        orig = Context.__dict__.get("__contains__")
        try:
            Context.__contains__ = lambda self, var: True
        except TypeError:
            self.skipTest("immutable type")
        try:
            for _ in range(100):
                self.assertIn(v, ctx)
        finally:
            Context.__contains__ = orig
        for _ in range(100):
            self.assertNotIn(v, ctx)


class IsoCalendarTest(unittest.TestCase):
    def test_isocalendar(self):
        import datetime as D

        days = [D.date(2020, 12, 28) + D.timedelta(k) for k in range(0, 3000, 3)]
        days += [D.date(1, 1, 1), D.date(9999, 12, 31), D.date(2021, 1, 3), D.date(2026, 12, 31)]
        acc = []
        for _ in range(3):
            for d in days:
                c = d.isocalendar()
                acc.append(tuple(c))
                dt = D.datetime(d.year, d.month, d.day, 5)
                self.assertEqual(dt.isocalendar(), c)
        c = D.date(2024, 12, 30).isocalendar()
        self.assertEqual((c.year, c.week, c.weekday), (2025, 1, 1))
        self.assertEqual(repr(c), "datetime.IsoCalendarDate(year=2025, week=1, weekday=1)")
        self.assertEqual(D.date(2021, 1, 3).isocalendar(), (2020, 53, 7))
        import hashlib

        self.assertEqual(
            hashlib.md5(repr(acc).encode()).hexdigest(), "4217a60c7a507e7f46575f95106a7f80")

        class MyDate(D.date):
            pass

        self.assertEqual(MyDate(2024, 12, 30).isocalendar(), (2025, 1, 1))


class ArrayFilemodeTest(unittest.TestCase):
    def test_tounicode(self):
        import array
        import warnings

        with warnings.catch_warnings():
            warnings.simplefilter("ignore", DeprecationWarning)
            u = array.array("u", "h\U0001f600\ud800x")
        w = array.array("w", "h\U0001f600x")
        for _ in range(HOT // 10):
            self.assertEqual(u.tounicode(), "h\U0001f600\ud800x")
            self.assertEqual(w.tounicode(), "h\U0001f600x")
        w2 = array.array("w")
        w2.frombytes((0xD800).to_bytes(4, sys.byteorder))
        with self.assertRaises(UnicodeDecodeError):
            w2.tounicode()
        with self.assertRaises(ValueError):
            array.array("i", [1]).tounicode()

    def test_filemode(self):
        import stat

        out = []
        # (Each portable file type; macOS's C module knows a whiteout too.)
        for kind in (0, 0o010000, 0o020000, 0o040000, 0o060000, 0o100000, 0o120000, 0o140000):
            for perm in range(0, 0o10000, 7):
                out.append(stat.filemode(kind | perm))
        for _ in range(HOT // 10):
            self.assertEqual(stat.filemode(0o100644), "-rw-r--r--")
            self.assertEqual(stat.filemode(0o040755), "drwxr-xr-x")
            self.assertEqual(stat.filemode(0o104755), "-rwsr-xr-x")
            self.assertEqual(stat.filemode(0o041777), "drwxrwxrwt")
            self.assertEqual(stat.filemode(0o120777), "lrwxrwxrwx")
        import hashlib

        self.assertEqual(hashlib.md5("".join(out).encode()).hexdigest(), "07d8c58fd53e45ee87c03e46c9699e94")



if __name__ == "__main__":
    unittest.main()
