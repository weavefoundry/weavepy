"""`datetime.time` values are built, read, hashed, compared and formatted
natively; `datetime.time()`, `timetz()`, `combine()`, `date.fromordinal()`
and `str()` of the date types run natively; dates and times hash natively
as dict keys; a field of a date held in a global is read in compiled code;
`setattr()` stores into a `__slots__` member in place. Each matches the
Python implementation, and every other shape still reaches it."""

import copy
import pickle
import unittest
import weakref
from datetime import date, datetime, time, timedelta, timezone

N = 300

UTC = timezone.utc
PLUS1 = timezone(timedelta(hours=1))
MINUS5 = timezone(timedelta(hours=-5, minutes=-30))

G_DATE = date(2024, 5, 17)
G_DT = datetime(2024, 5, 17, 13, 45, 12, 99)
G_TIME = time(13, 45, 12, 99)


class Holder:
    def __init__(self):
        self.d = G_DATE
        self.t = G_TIME


class MyTime(time):
    pass


class LoudDate(date):
    def __hash__(self):
        return 7


class TimeConstruction(unittest.TestCase):
    def test_positional_and_keyword_forms(self):
        for _ in range(N):
            a = time(1, 2, 3, 4)
            b = time(hour=1, minute=2, second=3, microsecond=4)
            c = time(1, 2, second=3, microsecond=4, fold=1)
            d = time()
            e = time(23, 59, 59, 999999, UTC)
            f = time(7, tzinfo=PLUS1)
        self.assertEqual((a.hour, a.minute, a.second, a.microsecond), (1, 2, 3, 4))
        self.assertEqual(a, b)
        self.assertEqual((c.fold, a.fold), (1, 0))
        self.assertEqual((d.hour, d.minute, d.second, d.microsecond, d.tzinfo), (0, 0, 0, 0, None))
        self.assertIs(e.tzinfo, UTC)
        self.assertIs(f.tzinfo, PLUS1)
        self.assertIs(type(a), time)
        self.assertEqual(repr(a), "datetime.time(1, 2, 3, 4)")
        self.assertEqual(repr(c), "datetime.time(1, 2, 3, 4, fold=1)")

    def test_errors_are_the_constructors(self):
        for bad in ((24,), (0, 60), (0, 0, 60), (0, 0, 0, 1000000), (-1,)):
            for _ in range(5):
                with self.assertRaises(ValueError):
                    time(*bad)
        for _ in range(5):
            with self.assertRaises(ValueError):
                time(1, fold=2)
            with self.assertRaises(TypeError):
                time("1")
            with self.assertRaises(TypeError):
                time(1.5)
            with self.assertRaises(TypeError):
                time(1, 2, 3, 4, "utc")
            with self.assertRaises(TypeError):
                time(1, 2, 3, 4, None, 1)
            with self.assertRaises(TypeError):
                time(1, hour=2)
            with self.assertRaises(TypeError):
                time(1, nope=2)

    def test_other_argument_types(self):
        class I(int):
            pass

        class Idx:
            def __index__(self):
                return 9

        for _ in range(N):
            a, b, c = time(True, False), time(I(3), I(4)), time(Idx())
        self.assertEqual((a.hour, a.minute, b.hour, b.minute, c.hour), (1, 0, 3, 4, 9))

    def test_subclass_and_pickle(self):
        for _ in range(N):
            m = MyTime(1, 2, 3)
        self.assertIs(type(m), MyTime)
        self.assertEqual(m, time(1, 2, 3))
        t = time(1, 2, 3, 4, PLUS1, fold=1)
        for proto in range(pickle.HIGHEST_PROTOCOL + 1):
            u = pickle.loads(pickle.dumps(t, proto))
            self.assertEqual((u, u.tzinfo, u.microsecond), (t, PLUS1, 4))
        self.assertEqual(copy.copy(t), t)
        self.assertEqual(copy.deepcopy(t), t)

    def test_fields_are_read_only(self):
        t = time(1, 2, 3)
        with self.assertRaises(AttributeError):
            t.hour = 5
        self.assertEqual(t.hour, 1)

    def test_replace(self):
        t = time(1, 2, 3, 4, UTC)
        for _ in range(N):
            u, v = t.replace(hour=5), t.replace(tzinfo=None, fold=1)
        self.assertEqual((u.hour, u.minute, u.tzinfo), (5, 2, UTC))
        self.assertEqual((v.tzinfo, v.fold, v.second), (None, 1, 3))


class TimeHashAndCompare(unittest.TestCase):
    def test_hash(self):
        a, b = time(1, 2, 3, 4), time(1, 2, 3, 4, fold=1)
        for _ in range(N):
            ha, hb, hc = hash(a), hash(b), hash(time(1, 2, 3, 4))
        self.assertEqual(ha, hb)
        self.assertEqual(ha, hc)
        self.assertEqual(ha, a.__hash__())
        self.assertEqual(ha, hash(bytes([1, 2, 3, 0, 0, 4])))
        self.assertNotEqual(hash(time(1, 2, 3, 5)), ha)

    def test_hash_with_zones(self):
        for _ in range(N):
            hu, hp = hash(time(1, 2, 3, tzinfo=UTC)), hash(time(2, 2, 3, tzinfo=PLUS1))
        # (Equal values hash equal; what an aware time's hash is built
        # from differs between CPython's C and Python implementations.)
        self.assertEqual(hp, hu)
        self.assertEqual(time(2, 2, 3, tzinfo=PLUS1), time(1, 2, 3, tzinfo=UTC))
        self.assertEqual(hu, time(1, 2, 3, tzinfo=UTC).__hash__())
        late = time(0, 30, tzinfo=PLUS1)
        self.assertEqual(hash(late), late.__hash__())
        self.assertEqual(hash(late), hash(time(0, 30, tzinfo=PLUS1)))

    def test_as_dict_and_set_keys(self):
        d = {time(1, 2): "a", time(3, 4): "b"}
        s = {time(1, 2), time(3, 4, tzinfo=UTC)}
        hits = 0
        for _ in range(N):
            hits += d[time(1, 2)] == "a"
            hits += time(3, 4) in d
            hits += time(1, 2) in s
            hits += time(4, 4, tzinfo=PLUS1) in s
            hits += time(9) not in s
        self.assertEqual(hits, 5 * N)

    def test_compare(self):
        a, b = time(1, 2, 3), time(1, 2, 4)
        for _ in range(N):
            got = (a < b, a <= b, a > b, a >= b, a == b, a != b, a == time(1, 2, 3))
        self.assertEqual(got, (True, True, False, False, False, True, True))
        self.assertEqual(time(1, fold=1), time(1))
        self.assertEqual(sorted([b, a, time(0, 59)]), [time(0, 59), a, b])
        self.assertEqual(max(a, b), b)

    def test_compare_zones(self):
        u, p = time(1, 2, 3, tzinfo=UTC), time(2, 2, 3, tzinfo=PLUS1)
        m = time(1, 2, 3, tzinfo=MINUS5)
        for _ in range(N):
            got = (u == p, u < p, u <= p, u < m, u == m, u == time(1, 2, 3, tzinfo=UTC))
        self.assertEqual(got, (True, False, True, True, False, True))
        naive = time(1, 2, 3)
        for _ in range(5):
            self.assertFalse(naive == u)
            self.assertTrue(naive != u)
            with self.assertRaises(TypeError):
                naive < u

    def test_compare_other_types(self):
        t = time(1)
        for _ in range(5):
            self.assertFalse(t == 1)
            self.assertTrue(t != "01:00:00")
            self.assertFalse(t == G_DT)
            with self.assertRaises(TypeError):
                t < 1
            with self.assertRaises(TypeError):
                t >= G_DATE
        self.assertTrue(MyTime(1) == t)
        self.assertTrue(t <= MyTime(1))


class TimeText(unittest.TestCase):
    def test_isoformat_and_str(self):
        cases = [
            (time(1, 2, 3), "01:02:03"),
            (time(1, 2, 3, 4), "01:02:03.000004"),
            (time(23, 59), "23:59:00"),
            (time(1, 2, 3, tzinfo=UTC), "01:02:03+00:00"),
            (time(1, 2, 3, 4, MINUS5), "01:02:03.000004-05:30"),
            (time(1, 2, 3, tzinfo=timezone(timedelta(seconds=3661))), "01:02:03+01:01:01"),
        ]
        for t, want in cases:
            for _ in range(N // 10):
                got = (t.isoformat(), str(t), "%s" % t, f"{t}")
            self.assertEqual(got, (want, want, want, want))

    def test_timespec_forms(self):
        t = time(1, 2, 3, 4567)
        for _ in range(N):
            got = (
                t.isoformat("hours"),
                t.isoformat(timespec="minutes"),
                t.isoformat("milliseconds"),
                t.isoformat(timespec="microseconds"),
            )
        self.assertEqual(got, ("01", "01:02", "01:02:03.004", "01:02:03.004567"))
        with self.assertRaises(ValueError):
            t.isoformat("days")
        self.assertEqual(MyTime(1, 2).isoformat(), "01:02:00")


class DatetimeParts(unittest.TestCase):
    def test_time_and_timetz(self):
        aware = datetime(2024, 5, 17, 13, 45, 12, 99, PLUS1, fold=1)
        for _ in range(N):
            a, b, c, d = G_DT.time(), G_DT.timetz(), aware.time(), aware.timetz()
        self.assertEqual(a, time(13, 45, 12, 99))
        self.assertEqual((a.tzinfo, b.tzinfo, c.tzinfo), (None, None, None))
        self.assertIs(d.tzinfo, PLUS1)
        self.assertEqual((c.fold, d.fold, a.fold), (1, 1, 0))
        self.assertIs(type(a), time)
        self.assertEqual(d, time(13, 45, 12, 99, PLUS1))

    def test_combine(self):
        t, tz = time(1, 2, 3, 4), time(1, 2, 3, 4, PLUS1, fold=1)
        for _ in range(N):
            a = datetime.combine(G_DATE, t)
            b = datetime.combine(G_DATE, tz)
            c = datetime.combine(G_DT, t)
            d = datetime.combine(G_DATE, tz, None)
            e = datetime.combine(G_DATE, t, tzinfo=UTC)
        self.assertEqual(a, datetime(2024, 5, 17, 1, 2, 3, 4))
        self.assertEqual((b.tzinfo, b.fold, b.hour), (PLUS1, 1, 1))
        self.assertEqual(c, a)
        self.assertIsNone(d.tzinfo)
        self.assertIs(e.tzinfo, UTC)
        self.assertIs(type(a), datetime)
        for bad in ((1, t), (G_DATE, 1), (G_DATE, G_DT)):
            with self.assertRaises(TypeError):
                datetime.combine(*bad)

        class Sub(datetime):
            pass

        self.assertIs(type(Sub.combine(G_DATE, t)), Sub)

    def test_fromordinal(self):
        n = G_DATE.toordinal()
        for i in range(N):
            d = date.fromordinal(n + (i & 7))
        self.assertEqual(d, G_DATE + timedelta(days=(N - 1) & 7))
        self.assertIs(type(d), date)
        self.assertEqual(date.fromordinal(1), date.min)
        self.assertEqual(date.fromordinal(date.max.toordinal()), date.max)
        self.assertEqual(datetime.fromordinal(n), datetime(2024, 5, 17))
        self.assertIs(type(datetime.fromordinal(n)), datetime)
        for bad in (0, -5, date.max.toordinal() + 1):
            with self.assertRaises((ValueError, OverflowError)):
                date.fromordinal(bad)
        with self.assertRaises(TypeError):
            date.fromordinal("1")

    def test_str(self):
        aware = datetime(2024, 5, 17, 1, 2, 3, tzinfo=MINUS5)
        for _ in range(N):
            got = (str(G_DATE), str(G_DT), str(aware), "%s|%s" % (G_DATE, G_DT), f"{G_DATE}")
        self.assertEqual(
            got,
            (
                "2024-05-17",
                "2024-05-17 13:45:12.000099",
                "2024-05-17 01:02:03-05:30",
                "2024-05-17|2024-05-17 13:45:12.000099",
                "2024-05-17",
            ),
        )

        class T(datetime):
            def isoformat(self, sep="T", timespec="auto"):
                return "mine" + sep

        self.assertEqual(str(T(2024, 1, 2)), "mine ")


class HashedDateValues(unittest.TestCase):
    def test_hash_matches_the_method(self):
        td = timedelta(days=3, seconds=17, microseconds=5)
        aware = datetime(2024, 5, 17, 13, tzinfo=PLUS1)
        for v in (G_DATE, G_DT, G_TIME, td, aware, date.min, datetime.max, timedelta(0)):
            for _ in range(N // 10):
                h = hash(v)
            self.assertEqual(h, v.__hash__())
            self.assertEqual(h, hash(copy.copy(v)))
            self.assertEqual(h, hash(pickle.loads(pickle.dumps(v))))

    def test_equal_values_hash_equal(self):
        a = datetime(2024, 5, 17, 13, tzinfo=PLUS1)
        b = datetime(2024, 5, 17, 12, tzinfo=UTC)
        for _ in range(N):
            ha, hb = hash(a), hash(b)
        self.assertEqual(a, b)
        self.assertEqual(ha, hb)
        self.assertEqual(hash(timedelta(hours=24)), hash(timedelta(days=1)))
        self.assertEqual(hash(date(2024, 5, 17)), hash(G_DATE))

    def test_dict_and_set_keys(self):
        days = {date(2024, 5, d): d for d in range(1, 29)}
        stamps = {datetime(2024, 5, 17, h) for h in range(24)}
        spans = {timedelta(hours=h): h for h in range(24)}
        total = 0
        for i in range(N):
            d = 1 + i % 28
            total += days[date(2024, 5, d)] == d
            total += date(2024, 6, d) not in days
            total += datetime(2024, 5, 17, i % 24) in stamps
            total += spans[timedelta(minutes=60 * (i % 24))] == i % 24
            total += days.get(G_DATE) == 17
        self.assertEqual(total, 5 * N)

    def test_subclass_hash_is_its_own(self):
        d = {LoudDate(2024, 5, 17): "loud"}
        for _ in range(N):
            h = hash(LoudDate(2024, 5, 17))
        self.assertEqual(h, 7)
        self.assertEqual(d[LoudDate(2024, 5, 17)], "loud")
        self.assertNotEqual(hash(G_DATE), 7)


class FieldsOfHeldValues(unittest.TestCase):
    def test_global_and_attribute_receivers(self):
        h = Holder()
        total = 0
        for _ in range(N):
            total += G_DATE.year + G_DATE.month + G_DATE.day
            total += G_DT.hour + G_DT.minute + G_DT.second + G_DT.microsecond
            total += G_TIME.hour + G_TIME.minute + G_TIME.second + G_TIME.microsecond + G_TIME.fold
            total += h.d.year + h.t.hour
        self.assertEqual(total, N * (2024 + 5 + 17 + 13 + 45 + 12 + 99 + 13 + 45 + 12 + 99 + 2024 + 13))
        self.assertIsNone(G_TIME.tzinfo)
        self.assertIsNone(h.t.tzinfo)

    def test_subclass_property_override(self):
        class Odd(time):
            @property
            def hour(self):
                return -1

        o = Odd(5, 6)
        for _ in range(N):
            got = (o.hour, o.minute)
        self.assertEqual(got, (-1, 6))


class Slotted:
    __slots__ = ("x", "y", "__weakref__")


class SlottedChild(Slotted):
    __slots__ = ("z",)


class Guarded:
    __slots__ = ("_v",)

    @property
    def v(self):
        return self._v

    @v.setter
    def v(self, value):
        self._v = value * 2


class Target:
    pass


class SetattrOnSlots(unittest.TestCase):
    def test_stores_by_name(self):
        s = Slotted()
        names = ("x", "y")
        for i in range(N):
            for name in names:
                setattr(s, name, i)
            setattr(s, "x", [i])
        self.assertEqual((s.x, s.y), ([N - 1], N - 1))

    def test_inherited_and_own_slots(self):
        c = SlottedChild()
        for i in range(N):
            setattr(c, "x", i)
            setattr(c, "z", i + 1)
        self.assertEqual((c.x, c.z), (N - 1, N))
        with self.assertRaises(AttributeError):
            setattr(c, "missing", 1)
        with self.assertRaises(AttributeError):
            c.y

    def test_property_setter_still_runs(self):
        g = Guarded()
        for i in range(N):
            setattr(g, "v", i)
            setattr(g, "_v", g._v + 1)
        self.assertEqual(g.v, 2 * (N - 1) + 1)

    def test_old_value_is_released(self):
        s = Slotted()
        refs = []
        for _ in range(50):
            t = Target()
            refs.append(weakref.ref(t))
            setattr(s, "x", t)
        del t
        self.assertEqual(sum(r() is not None for r in refs), 1)
        setattr(s, "x", None)
        self.assertEqual(sum(r() is not None for r in refs), 0)

    def test_setattr_hook_is_asked(self):
        class Hooked:
            __slots__ = ("a", "log")

            def __setattr__(self, name, value):
                object.__setattr__(self, name, value)
                if name != "log":
                    object.__setattr__(self, "log", name)

        h = Hooked()
        for i in range(N):
            setattr(h, "a", i)
        self.assertEqual((h.a, h.log), (N - 1, "a"))


if __name__ == "__main__":
    unittest.main()
