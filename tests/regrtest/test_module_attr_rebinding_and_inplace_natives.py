"""A store to a module attribute from outside the module rebinds an
existing name in place: the module's own functions (compiled or not)
see the new value at once, a displaced value dies at once, and new
names, dunders and module subclasses behave as before. Native functions
that never look at the calling frame (`sys.getsizeof`, `abc`'s checks,
`int.from_bytes`, `time.mktime`, the `warnings` and `datetime` helpers)
run in place from compiled code with the same results."""

import abc
import sys
import time
import types
import typing
import unittest
import warnings
import weakref
from datetime import date, datetime, timedelta

N = 300

SOURCE = """
scale = 1
label = "a"

def helper(x):
    return x + 1

def read():
    return scale

def total(n):
    s = 0
    for i in range(n):
        s += scale
    return s

def apply(n):
    s = 0
    for i in range(n):
        s += helper(i)
    return s

def tag():
    return label + "!"

def rebind(v):
    global scale
    scale = v
"""


def fresh_module(name="rebinding_target"):
    m = types.ModuleType(name)
    exec(SOURCE, m.__dict__)
    return m


class Probe:
    def __init__(self, log, name):
        self.log, self.name = log, name

    def __del__(self):
        self.log.append(self.name)


class Rebinding(unittest.TestCase):
    def test_reads_follow_outside_stores(self):
        m = fresh_module()
        for i in range(N):
            m.scale = i
            self.assertEqual(m.read(), i)
            self.assertEqual(m.scale, i)
        m.label = "b"
        self.assertEqual(m.tag(), "b!")

    def test_hot_loops_see_the_new_value(self):
        m = fresh_module()
        for _ in range(8):
            self.assertEqual(m.total(20000), 20000)
        m.scale = 3
        self.assertEqual(m.total(20000), 60000)
        m.scale = 2.5
        self.assertEqual(m.total(4), 10.0)
        m.rebind(7)
        self.assertEqual((m.scale, m.total(10)), (7, 70))

    def test_rebound_callee(self):
        m = fresh_module()
        for _ in range(8):
            self.assertEqual(m.apply(20000), sum(range(1, 20001)))
        m.helper = lambda x: x * 2
        self.assertEqual(m.apply(10), 90)
        m.helper = abs
        self.assertEqual(m.apply(10), 45)

    def test_store_in_a_loop_between_calls(self):
        m = fresh_module()
        got = 0
        for i in range(N):
            m.scale = i & 3
            got += m.total(5)
        self.assertEqual(got, 5 * sum(i & 3 for i in range(N)))

    def test_displaced_value_dies_at_once(self):
        m = fresh_module()
        log = []
        for i in range(50):
            m.scale = Probe(log, i)
        self.assertEqual(log, list(range(49)))
        m.scale = None
        self.assertEqual(log, list(range(50)))

    def test_shared_displaced_value_lives(self):
        m = fresh_module()
        keep = [Probe([], i) for i in range(5)]
        refs = [weakref.ref(k) for k in keep]
        for i in range(N):
            m.scale = keep[i % 5]
        self.assertIs(m.scale, keep[(N - 1) % 5])
        self.assertTrue(all(r() is not None for r in refs))
        self.assertEqual([k.log for k in keep], [[]] * 5)

    def test_new_names_and_deletes(self):
        m = fresh_module()
        for i in range(N):
            setattr(m, "extra%d" % (i % 7), i)
            m.fresh = i
            self.assertEqual(m.fresh, i)
            del m.fresh
            self.assertFalse(hasattr(m, "fresh"))
        self.assertEqual(m.extra0, 294)
        self.assertEqual(m.read(), 1)
        with self.assertRaises(AttributeError):
            del m.never_set

    def test_dunders_and_dict_view(self):
        m = fresh_module()
        m.__doc__ = "doc"
        m.__custom__ = 5
        self.assertEqual((m.__doc__, m.__custom__), ("doc", 5))
        d = m.__dict__
        for i in range(N):
            m.scale = i
            self.assertEqual(d["scale"], i)
            d["scale"] = -i
            self.assertEqual(m.read(), -i)

    def test_module_subclass_setattr(self):
        class Watching(types.ModuleType):
            def __setattr__(self, name, value):
                seen.append(name)
                super().__setattr__(name, value)

        seen = []
        m = Watching("watching")
        exec(SOURCE, m.__dict__)
        for i in range(20):
            m.scale = i
        self.assertEqual(seen, ["scale"] * 20)
        self.assertEqual(m.read(), 19)

    def test_imported_names_follow(self):
        m = fresh_module("rebinding_importer")
        sys.modules[m.__name__] = m
        try:
            ns = {}
            exec("import rebinding_importer as r\ndef f():\n    return r.scale\n", ns)
            for i in range(N):
                m.scale = i
                self.assertEqual(ns["f"](), i)
        finally:
            del sys.modules[m.__name__]


class Sized:
    def __sizeof__(self):
        return 1000


class Shape(abc.ABC):
    @abc.abstractmethod
    def area(self): ...


class Square(Shape):
    def area(self):
        return 1


class Hooked(abc.ABC):
    calls = 0

    @classmethod
    def __subclasshook__(cls, other):
        Hooked.calls += 1
        return hasattr(other, "quack") or NotImplemented


class Duck:
    def quack(self):
        return "quack"


@typing.runtime_checkable
class Quacks(typing.Protocol):
    def quack(self): ...


class InPlaceNatives(unittest.TestCase):
    def test_getsizeof(self):
        base = sys.getsizeof(Sized()) - 1000
        for _ in range(N):
            got = (sys.getsizeof(1), sys.getsizeof("abc"), sys.getsizeof(Sized()), sys.getsizeof([]))
        self.assertEqual(got[2], 1000 + base)
        self.assertEqual(got, (sys.getsizeof(1), sys.getsizeof("abc"), 1000 + base, sys.getsizeof([])))
        self.assertTrue(all(isinstance(n, int) and n > 0 for n in got))

        class Broken:
            def __sizeof__(self):
                raise ValueError("no size")

        for _ in range(5):
            with self.assertRaises(ValueError):
                sys.getsizeof(Broken())
            with self.assertRaises(ValueError):
                sys.getsizeof(Broken(), 7)

    def test_abc_checks(self):
        sq, d = Square(), Duck()
        hits = 0
        for _ in range(N):
            hits += isinstance(sq, Shape)
            hits += issubclass(Square, Shape)
            hits += not isinstance(d, Shape)
            hits += isinstance(d, Hooked)
            hits += not isinstance(1, Hooked)
            hits += isinstance(d, Quacks)
            hits += not isinstance(sq, Quacks)
        self.assertEqual(hits, 7 * N)
        self.assertGreater(Hooked.calls, 0)

        class Late:
            pass

        self.assertFalse(isinstance(Late(), Shape))
        Shape.register(Late)
        for _ in range(N):
            self.assertTrue(isinstance(Late(), Shape))

    def test_abc_errors(self):
        for _ in range(5):
            with self.assertRaises(TypeError):
                issubclass(1, Shape)
            with self.assertRaises(TypeError):
                Shape()

    def test_from_bytes(self):
        for i in range(N):
            a = int.from_bytes(b"\x01\x02", "big")
            b = int.from_bytes(map(int, ("1", "2")), "big")
            c = int.from_bytes([255, i & 255], byteorder="little", signed=True)
            d = int.from_bytes(bytes([i & 255]))
            e = int.from_bytes((x for x in (1, 0)), "little")
        self.assertEqual((a, b, d, e), (258, 258, (N - 1) & 255, 1))
        self.assertEqual(c, int.from_bytes(bytes([255, (N - 1) & 255]), "little", signed=True))
        for _ in range(5):
            with self.assertRaises(ValueError):
                int.from_bytes(b"\x01", "middle")
            with self.assertRaises((TypeError, ValueError)):
                int.from_bytes([256], "big")

        class I(int):
            pass

        self.assertIs(type(I.from_bytes(b"\x01", "big")), I)

    def test_mktime(self):
        st = time.localtime(1700000000)
        for _ in range(N):
            t = time.mktime(st)
        self.assertEqual(t, 1700000000.0)
        with self.assertRaises(TypeError):
            time.mktime(1)

    def test_catch_warnings(self):
        before = (warnings.filters[:], warnings.showwarning)
        for i in range(N):
            with warnings.catch_warnings():
                warnings.simplefilter("ignore")
                warnings.warn("quiet")
            with warnings.catch_warnings(record=True) as log:
                warnings.simplefilter("always")
                warnings.warn("loud %d" % i)
            self.assertEqual(len(log), 1)
            self.assertEqual(str(log[0].message), "loud %d" % i)
        self.assertEqual((warnings.filters, warnings.showwarning), before)

    def test_nested_catch_warnings(self):
        for _ in range(N // 10):
            with warnings.catch_warnings():
                warnings.simplefilter("error")
                with warnings.catch_warnings():
                    warnings.simplefilter("ignore")
                    warnings.warn("inner")
                with self.assertRaises(UserWarning):
                    warnings.warn("outer")


class Day(date):
    pass


class Stamp(datetime):
    pass


class DateHelpers(unittest.TestCase):
    def test_subclass_paths(self):
        for i in range(N):
            d = Day(2024, 1 + i % 12, 1 + i % 28)
            s = Stamp(2024, 5, 17, i % 24, i % 60)
            got = (d.toordinal(), d.weekday(), d.isocalendar()[1], s.timetuple()[3], s.isoformat())
        last = N - 1
        want_d = date(2024, 1 + last % 12, 1 + last % 28)
        want_s = datetime(2024, 5, 17, last % 24, last % 60)
        self.assertEqual(
            got,
            (
                want_d.toordinal(),
                want_d.weekday(),
                want_d.isocalendar()[1],
                want_s.timetuple()[3],
                want_s.isoformat(),
            ),
        )
        self.assertIs(type(d + timedelta(days=1)), Day)

    def test_calendar_methods(self):
        d0 = date(2024, 5, 17)
        for i in range(N):
            d = d0 + timedelta(days=i)
            iso = d.isocalendar()
            tt = d.timetuple()
        self.assertEqual(tuple(iso), (d.isocalendar().year, d.isocalendar().week, d.isocalendar().weekday))
        self.assertEqual(date.fromisocalendar(*iso), d)
        self.assertEqual((tt.tm_year, tt.tm_mon, tt.tm_mday), (d.year, d.month, d.day))
        self.assertEqual(tt.tm_yday, d.toordinal() - date(d.year, 1, 1).toordinal() + 1)


R_UP = range(0, 100, 3)
R_DOWN = range(50, -50, -7)


class RangeLanes(unittest.TestCase):
    def test_membership_matches_a_list(self):
        for r in (R_UP, R_DOWN, range(5), range(0), range(10, 0), range(-3, 3), range(7, 8)):
            items = list(r)
            for _ in range(3):
                for v in range(-60, 110):
                    self.assertEqual(v in r, v in items, (r, v))

    def test_membership_in_a_hot_loop(self):
        hits = 0
        for i in range(N * 10):
            hits += i in R_UP
            hits += -i in R_DOWN
        self.assertEqual(hits, sum(i in list(R_UP) for i in range(N * 10)) + sum(-i in list(R_DOWN) for i in range(N * 10)))

    def test_other_operands(self):
        class Three:
            def __eq__(self, other):
                return other == 3

            def __hash__(self):
                return 3

        for _ in range(N):
            got = (
                True in R_UP,
                3.0 in R_UP,
                3.5 in R_UP,
                "3" in R_UP,
                None in R_UP,
                Three() in R_UP,
                2**70 in R_UP,
                2**70 in range(0, 2**80, 2**10),
                (2**70 + 1) in range(0, 2**80, 2**10),
            )
        self.assertEqual(got, (False, True, False, False, False, True, False, True, False))
        self.assertIn(False, R_UP)

    def test_slices_match_a_list(self):
        for r in (R_UP, R_DOWN, range(5), range(0)):
            items = list(r)
            for sl in (
                slice(2, 8),
                slice(None, 3),
                slice(-3, None),
                slice(None, None, 2),
                slice(None, None, -1),
                slice(8, 2, -2),
                slice(100, 200),
                slice(-100, 2),
                slice(5, 5),
            ):
                for _ in range(20):
                    got = r[sl]
                self.assertIs(type(got), range)
                self.assertEqual(list(got), items[sl], (r, sl))

    def test_slices_in_a_hot_loop(self):
        total = 0
        for i in range(N * 10):
            total += len(R_UP[2:8]) + R_UP[1:][0] + R_DOWN[::-1][i & 3]
        want = sum(6 + 3 + list(R_DOWN)[::-1][i & 3] for i in range(N * 10))
        self.assertEqual(total, want)
        with self.assertRaises(ValueError):
            R_UP[::0]
        with self.assertRaises(TypeError):
            R_UP["a":]


class BytearrayRuns(unittest.TestCase):
    def test_deleted_runs_match_a_list(self):
        for sl in (
            slice(None, 3),
            slice(-2, None),
            slice(2, 5),
            slice(5, 2),
            slice(0, 0),
            slice(None, None),
            slice(100, 200),
            slice(-100, 2),
            slice(None, None, 2),
            slice(None, None, -1),
            slice(1, None, 3),
        ):
            for _ in range(20):
                buf = bytearray(range(10))
                ref = list(range(10))
                del buf[sl]
                del ref[sl]
            self.assertEqual(list(buf), ref, sl)

    def test_consumed_prefix_loop(self):
        buf = bytearray()
        taken = []
        for i in range(N):
            buf.extend(bytes([i & 255, 1, 2]))
            taken.append(buf[0])
            del buf[:2]
            del buf[-1:]
        self.assertEqual(taken, [i & 255 for i in range(N)])
        self.assertEqual(buf, bytearray())

    def test_exported_buffer_refuses(self):
        buf = bytearray(b"abcdef")
        with memoryview(buf):
            for _ in range(5):
                with self.assertRaises(BufferError):
                    del buf[:2]
            del buf[2:2]
        del buf[:2]
        self.assertEqual(buf, b"cdef")

    def test_other_keys_and_subclasses(self):
        class Buf(bytearray):
            pass

        class Idx:
            def __index__(self):
                return 1

        for _ in range(N // 10):
            b = Buf(b"abcdef")
            del b[:2]
            del b[Idx() :]
            c = bytearray(b"abcdef")
            del c[Idx() : 3]
        self.assertEqual((b, type(b), c), (b"c", Buf, b"adef"))
        with self.assertRaises(TypeError):
            del c["a":]
        with self.assertRaises(ValueError):
            del c[::0]


class Meta(type):
    def __bool__(cls):
        return cls.flag


class Flagged(metaclass=Meta):
    flag = False


class LenMeta(type):
    def __len__(cls):
        return cls.size


class Counted(metaclass=LenMeta):
    size = 0


T_VALUES = [
    (ValueError, True),
    (unittest.TestCase, True),
    (types.MappingProxyType({}), False),
    (types.MappingProxyType({1: 2}), True),
    (types.SimpleNamespace(), True),
    (slice(0), True),
    (range(0), False),
    (range(3), True),
    (range(5, 0), False),
    (range(5, 0, -1), True),
    (memoryview(b""), False),
    (memoryview(b"a"), True),
    (0j, False),
    (1j, True),
    (complex(0.0, -0.0), False),
    (property(), True),
    (staticmethod(len), True),
    ({}.keys(), False),
    ({1: 2}.items(), True),
    (b"", False),
    (bytearray(b"a"), True),
    (frozenset(), False),
    (2**80, True),
    (len, True),
    (sys, True),
]


class NativeTruth(unittest.TestCase):
    def test_or_and_forms(self):
        for value, want in T_VALUES:
            picked = taken = 0
            for i in range(N):
                x = value or "other"
                y = value and "kept"
                picked += x is value
                taken += y == "kept"
                if value and i >= 0:
                    taken += 1
                if not value:
                    picked -= 1
            self.assertEqual((picked, taken), (N, 2 * N) if want else (-N, 0), value)
            self.assertIs(bool(value), want)

    def test_metaclass_decides(self):
        hits = 0
        for i in range(N):
            Flagged.flag = bool(i & 1)
            Counted.size = i & 1
            hits += (Flagged or 0) is Flagged
            hits += (Counted and 1) == 1
        self.assertEqual(hits, 2 * (N // 2))
        Flagged.flag, Counted.size = False, 0
        for _ in range(N):
            self.assertEqual((Flagged or "f", Counted or "c"), ("f", "c"))

    def test_changing_containers(self):
        d = {}
        keys, proxy = d.keys(), types.MappingProxyType(d)
        seen = []
        for i in range(N):
            if i & 1:
                d[1] = 2
            else:
                d.clear()
            seen.append((bool(keys or 0), bool(proxy or 0)))
        self.assertEqual(seen, [(bool(i & 1), bool(i & 1)) for i in range(N)])

    def test_released_memoryview(self):
        mv = memoryview(b"ab")
        mv.release()
        for _ in range(5):
            with self.assertRaises(ValueError):
                bool(mv)


if __name__ == "__main__":
    unittest.main()
