"""An aware `datetime` whose `tzinfo` is a `zoneinfo.ZoneInfo` asks its
zone for offsets natively: construction, `replace`, `utcoffset`, `dst`,
`tzname`, comparison, subtraction, hashing, `timestamp`, `isoformat`,
`astimezone`, `now` and `fromtimestamp`. Each matches what the zone's own
Python methods compute, including in gaps and folds, and anything unusual
about the zone (a subclass that overrides a method, an instance
attribute, another `tzinfo` class) still runs its code."""

import pickle
import unittest
import zoneinfo
from datetime import datetime, time, timedelta, timezone, tzinfo

try:
    NY = zoneinfo.ZoneInfo("America/New_York")
    LONDON = zoneinfo.ZoneInfo("Europe/London")
    KOLKATA = zoneinfo.ZoneInfo("Asia/Kolkata")
    LORD_HOWE = zoneinfo.ZoneInfo("Australia/Lord_Howe")
    ZUTC = zoneinfo.ZoneInfo("UTC")
except zoneinfo.ZoneInfoNotFoundError:
    raise unittest.SkipTest("no IANA time zone data on this system")

ZONES = (NY, LONDON, KOLKATA, LORD_HOWE, ZUTC)
UTC = timezone.utc
N = 200

# CPython's C `ZoneInfo` keeps its data out of reach; the checks that
# read or replace a zone's attributes are for the Python class, whose
# data WeavePy's natives read in place.
python_zone = unittest.skipUnless(
    hasattr(NY, "_find_trans"), "the Python ZoneInfo's attributes"
)

# Moments around transitions (both rules in force since 2007), far from
# them, before the zones' first rules and past their last listed ones.
STAMPS = [
    0, 1, 86399, 10**9, 1700000000,
    1710054000 - 1, 1710054000, 1710054000 + 3600,  # New York springs forward
    1730613600 - 3600, 1730613600 - 1, 1730613600, 1730613600 + 1800,  # and falls back
    1711846800 - 1, 1711846800, 1729990800 - 1, 1729990800,  # London
    1143943200, 2140668000, 2140668001, 4102444800,
    -1, -10**9, -(2**31), 951782400, 1583020800,
]


def hours(n):
    return timedelta(hours=n)


class Lookups(unittest.TestCase):
    def test_known_offsets(self):
        winter = datetime(2024, 1, 15, 12, tzinfo=NY)
        summer = datetime(2024, 7, 15, 12, tzinfo=NY)
        for _ in range(N):
            got = (winter.utcoffset(), winter.dst(), winter.tzname(),
                   summer.utcoffset(), summer.dst(), summer.tzname())
        self.assertEqual(got, (hours(-5), hours(0), "EST", hours(-4), hours(1), "EDT"))
        self.assertEqual(datetime(2024, 7, 1, tzinfo=LONDON).utcoffset(), hours(1))
        self.assertEqual(datetime(2024, 7, 1, tzinfo=KOLKATA).utcoffset(), timedelta(hours=5, minutes=30))
        self.assertEqual(datetime(2024, 1, 1, tzinfo=LORD_HOWE).utcoffset(), hours(11))
        self.assertEqual(datetime(2024, 7, 1, tzinfo=LORD_HOWE).utcoffset(), timedelta(hours=10, minutes=30))
        self.assertEqual(datetime(2024, 7, 1, tzinfo=ZUTC).utcoffset(), hours(0))

    def test_gap_and_fold(self):
        gap = datetime(2024, 3, 10, 2, 30, tzinfo=NY)
        early = datetime(2024, 11, 3, 1, 30, tzinfo=NY)
        late = early.replace(fold=1)
        for _ in range(N):
            got = (gap.utcoffset(), gap.replace(fold=1).utcoffset(),
                   early.utcoffset(), late.utcoffset(), early.tzname(), late.tzname())
        self.assertEqual(got, (hours(-5), hours(-4), hours(-4), hours(-5), "EDT", "EST"))
        self.assertEqual(late.timestamp() - early.timestamp(), 3600.0)
        self.assertEqual(early.isoformat(), "2024-11-03T01:30:00-04:00")
        self.assertEqual(late.isoformat(), "2024-11-03T01:30:00-05:00")

    def test_matches_the_zones_own_methods(self):
        for z in ZONES:
            for t in STAMPS:
                d = datetime.fromtimestamp(t, z)
                naive = d.replace(tzinfo=None)
                for fold in (0, 1):
                    w = naive.replace(tzinfo=z, fold=fold)
                    self.assertIs(w.utcoffset(), z.utcoffset(w), (z.key, t, fold))
                    self.assertIs(w.dst(), z.dst(w))
                    self.assertEqual(w.tzname(), z.tzname(w))

    @python_zone
    def test_matches_find_trans(self):
        for z in ZONES:
            for t in STAMPS:
                d = datetime.fromtimestamp(t, z)
                for fold in (0, 1):
                    w = d.replace(fold=fold)
                    tti = z._find_trans(w)
                    self.assertIs(w.utcoffset(), tti.utcoff)
                    self.assertIs(w.dst(), tti.dstoff)
                    self.assertIs(w.tzname(), tti.tzname)

    def test_fromutc_matches_the_zones_own(self):
        for z in ZONES:
            for t in STAMPS:
                u = datetime.fromtimestamp(t, UTC)
                want = z.fromutc(u.replace(tzinfo=z))
                got = u.astimezone(z)
                self.assertEqual((got.replace(tzinfo=None), got.fold), (want.replace(tzinfo=None), want.fold), (z.key, t))
                self.assertIs(got.tzinfo, z)
                again = datetime.fromtimestamp(t, z)
                self.assertEqual((again.replace(tzinfo=None), again.fold), (got.replace(tzinfo=None), got.fold))
                self.assertEqual(got.timestamp(), float(t))

    def test_round_trips(self):
        for z in ZONES:
            for t in STAMPS:
                d = datetime.fromtimestamp(t + 0.25, z)
                self.assertEqual(d.timestamp(), t + 0.25)
                u = d.astimezone(UTC)
                self.assertEqual(u - d, timedelta(0))
                self.assertEqual(u.astimezone(z).isoformat(), d.isoformat())
                self.assertEqual(d.astimezone(NY).astimezone(z).isoformat(), d.isoformat())
                # (A time whose offset depends on its fold equals no
                # other zone's, and hashes as its first reading.)
                settled = d.utcoffset() == d.replace(fold=1 - d.fold).utcoffset()
                self.assertEqual(u == d, settled)
                self.assertEqual(datetime.fromisoformat(d.isoformat()) == d, settled)
                if d.fold == 0:
                    self.assertEqual(hash(u), hash(d))
                self.assertEqual(hash(d), hash(d.replace(fold=0)))

    def test_now(self):
        for z in ZONES:
            a = datetime.now(z)
            b = datetime.now(UTC)
            self.assertIs(a.tzinfo, z)
            self.assertLess(abs((b - a).total_seconds()), 5)
            self.assertEqual(a.utcoffset(), z.utcoffset(a))


class Arithmetic(unittest.TestCase):
    def test_same_zone_compares_wall_times(self):
        early = datetime(2024, 11, 3, 1, 30, tzinfo=NY)
        late = early.replace(fold=1)
        for _ in range(N):
            got = (early == late, early < late, late - early, hash(early) == hash(late))
        self.assertEqual(got, (True, False, timedelta(0), True))
        a = datetime(2024, 3, 9, 12, tzinfo=NY)
        b = datetime(2024, 3, 10, 12, tzinfo=NY)
        self.assertEqual(b - a, timedelta(days=1))
        self.assertEqual(b.astimezone(UTC) - a.astimezone(UTC), timedelta(hours=23))

    def test_other_zone_compares_instants(self):
        a = datetime(2024, 7, 1, 12, tzinfo=NY)
        b = datetime(2024, 7, 1, 17, tzinfo=LONDON)
        c = datetime(2024, 7, 1, 21, 30, tzinfo=KOLKATA)
        for _ in range(N):
            got = (a == b, a == c, a < b, a <= c, b - a, c - b, a != b)
        self.assertEqual(got, (True, True, False, True, timedelta(0), timedelta(0), False))
        self.assertEqual(len({a, b, c, a.astimezone(UTC)}), 1)
        self.assertEqual(sorted([c + hours(1), a, b - hours(1)])[0], b - hours(1))

    def test_a_time_whose_offset_depends_on_fold_equals_no_other_zones(self):
        early = datetime(2024, 11, 3, 1, 30, tzinfo=NY)
        late = early.replace(fold=1)
        gap = datetime(2024, 3, 10, 2, 30, tzinfo=NY)
        for _ in range(N):
            got = (early == early.astimezone(UTC), late == late.astimezone(UTC),
                   gap == gap.astimezone(UTC), early != early.astimezone(LONDON))
        self.assertEqual(got, (False, False, False, True))
        # (Ordering still goes by the instant.)
        self.assertFalse(early < early.astimezone(UTC))
        self.assertTrue(early <= early.astimezone(UTC))
        self.assertEqual(early.astimezone(UTC) - early, timedelta(0))
        self.assertLess(early.astimezone(UTC), late.astimezone(UTC))

    def test_naive_and_aware_do_not_mix(self):
        aware = datetime(2024, 7, 1, 12, tzinfo=NY)
        naive = datetime(2024, 7, 1, 12)
        for _ in range(20):
            self.assertFalse(aware == naive)
            self.assertTrue(aware != naive)
            with self.assertRaises(TypeError):
                aware < naive
            with self.assertRaises(TypeError):
                aware - naive
            with self.assertRaises(TypeError):
                naive - aware

    def test_shifts_keep_the_zone_and_wall_time(self):
        d = datetime(2024, 3, 9, 12, tzinfo=NY)
        for _ in range(N):
            e = d + timedelta(days=1)
            f = e - timedelta(days=1)
        self.assertIs(e.tzinfo, NY)
        self.assertEqual((e.hour, e.utcoffset()), (12, hours(-4)))
        self.assertEqual((f, f.utcoffset()), (d, hours(-5)))

    def test_parts(self):
        d = datetime(2024, 7, 1, 12, 30, 15, 250, tzinfo=NY, fold=1)
        for _ in range(N):
            got = (d.tzinfo is NY, d.fold, d.time(), d.timetz().tzinfo is NY, d.date().isoformat(),
                   str(d), d.strftime("%H:%M %z"), d.replace(tzinfo=None).tzinfo)
        self.assertEqual(got, (True, 1, time(12, 30, 15, 250, fold=1), True, "2024-07-01",
                               "2024-07-01 12:30:15.000250-04:00", "12:30 -0400", None))
        self.assertEqual(d.strftime("%Z"), "EDT")

    def test_pickle_and_copy(self):
        import copy

        d = datetime(2024, 11, 3, 1, 30, tzinfo=NY, fold=1)
        for proto in range(pickle.HIGHEST_PROTOCOL + 1):
            e = pickle.loads(pickle.dumps(d, proto))
            # (Only protocol 4 and later keep the fold.)
            want = (1, hours(-5)) if proto > 3 else (0, hours(-4))
            self.assertEqual((e, e.fold, e.utcoffset()), (d, *want))
            self.assertIs(e.tzinfo, NY)
        self.assertIs(copy.deepcopy(d).tzinfo, NY)

    def test_range_ends(self):
        self.assertEqual(datetime.max.replace(tzinfo=ZUTC).isoformat(), "9999-12-31T23:59:59.999999+00:00")
        with self.assertRaises(OverflowError):
            datetime.max.replace(tzinfo=UTC).astimezone(KOLKATA)
        with self.assertRaises(OverflowError):
            datetime.min.replace(tzinfo=UTC).astimezone(NY)
        with self.assertRaises(OverflowError):
            datetime.max.replace(tzinfo=NY).astimezone(UTC)
        self.assertEqual(datetime.min.replace(tzinfo=ZUTC).timestamp(), -62135596800.0)
        early = datetime.min.replace(tzinfo=KOLKATA)
        self.assertEqual(early.timestamp(), -62135596800.0 - early.utcoffset().total_seconds())


class OtherZones(unittest.TestCase):
    def test_subclass_override_is_asked(self):
        class Shifted(zoneinfo.ZoneInfo):
            def utcoffset(self, dt):
                return timedelta(hours=7)

        z = Shifted("America/New_York")
        d = datetime(2024, 7, 1, 12, tzinfo=z)
        for _ in range(N):
            got = (d.utcoffset(), d.isoformat(), d == datetime(2024, 7, 1, 5, tzinfo=UTC), d.dst())
        self.assertEqual(got, (hours(7), "2024-07-01T12:00:00+07:00", True, hours(1)))

    def test_plain_subclass_is_served(self):
        class Mine(zoneinfo.ZoneInfo):
            pass

        z = Mine("Europe/London")
        d = datetime(2024, 7, 1, 12, tzinfo=z)
        for _ in range(N):
            got = (d.utcoffset(), d.tzname(), d.astimezone(UTC).hour, datetime(2024, 7, 1, 11, tzinfo=UTC).astimezone(z).hour)
        self.assertEqual(got, (hours(1), "BST", 11, 12))

    @python_zone
    def test_instance_attribute_is_asked(self):
        z = zoneinfo.ZoneInfo.no_cache("America/New_York")
        d = datetime(2024, 7, 1, 12, tzinfo=z)
        for _ in range(20):
            self.assertEqual(d.utcoffset(), hours(-4))
        z.utcoffset = lambda dt: timedelta(hours=2)
        for _ in range(20):
            self.assertEqual(d.utcoffset(), hours(2))
            self.assertEqual(d.isoformat(), "2024-07-01T12:00:00+02:00")
        del z.utcoffset
        z.note = "extra"
        for _ in range(20):
            self.assertEqual(d.utcoffset(), hours(-4))

    def test_class_edit_is_seen(self):
        class Mine(zoneinfo.ZoneInfo):
            pass

        z = Mine("America/New_York")
        d = datetime(2024, 7, 1, 12, tzinfo=z)
        for _ in range(20):
            self.assertEqual(d.utcoffset(), hours(-4))
        Mine.utcoffset = lambda self, dt: timedelta(minutes=90)
        for _ in range(20):
            self.assertEqual(d.utcoffset(), timedelta(minutes=90))
            self.assertEqual(d.timestamp(), datetime(2024, 7, 1, 10, 30, tzinfo=UTC).timestamp())
        del Mine.utcoffset
        for _ in range(20):
            self.assertEqual(d.utcoffset(), hours(-4))

    @python_zone
    def test_changed_zone_data_is_read(self):
        z = zoneinfo.ZoneInfo.no_cache("Asia/Kolkata")
        d = datetime(2024, 7, 1, 12, tzinfo=z)
        for _ in range(20):
            self.assertEqual(d.utcoffset(), timedelta(hours=5, minutes=30))
        other = zoneinfo.ZoneInfo.no_cache("Europe/London")
        for name in ("_trans_utc", "_trans_local", "_ttinfos", "_tti_before", "_tz_after"):
            setattr(z, name, getattr(other, name))
        for _ in range(20):
            self.assertEqual(d.utcoffset(), hours(1))
            self.assertEqual(d.tzname(), "BST")

    def test_another_tzinfo_class(self):
        class Fixed(tzinfo):
            def __init__(self, minutes):
                self.minutes = minutes

            def utcoffset(self, dt):
                return timedelta(minutes=self.minutes)

            def dst(self, dt):
                return None

            def tzname(self, dt):
                return "F%d" % self.minutes

        z = Fixed(90)
        for _ in range(N):
            d = datetime(2024, 7, 1, 12, tzinfo=z)
            e = d.replace(hour=13)
            got = (d.utcoffset(), d.tzname(), d.dst(), e.tzinfo is z, (e - d), d == datetime(2024, 7, 1, 10, 30, tzinfo=UTC),
                   d.isoformat(), d.astimezone(NY).hour, hash(d) == hash(d.astimezone(UTC)))
        self.assertEqual(got, (timedelta(minutes=90), "F90", None, True, hours(1), True,
                               "2024-07-01T12:00:00+01:30", 6, True))

    def test_bad_offsets_raise(self):
        class Bad(tzinfo):
            def __init__(self, value):
                self.value = value

            def utcoffset(self, dt):
                return self.value

        for _ in range(5):
            with self.assertRaises(TypeError):
                datetime(2024, 1, 1, tzinfo=Bad(5)).utcoffset()
            with self.assertRaises(ValueError):
                datetime(2024, 1, 1, tzinfo=Bad(timedelta(days=2))).utcoffset()
            self.assertIsNone(datetime(2024, 1, 1, tzinfo=Bad(None)).utcoffset())

    def test_tzinfo_argument_is_checked(self):
        for bad in (5, "x", object(), zoneinfo.ZoneInfo):
            with self.assertRaises(TypeError):
                datetime(2024, 1, 1, tzinfo=bad)
            with self.assertRaises(TypeError):
                datetime(2024, 1, 1).replace(tzinfo=bad)
            with self.assertRaises(TypeError):
                time(1, tzinfo=bad)

    def test_time_with_a_zone(self):
        t = time(12, 30, tzinfo=NY)
        for _ in range(20):
            self.assertIs(t.tzinfo, NY)
            self.assertIsNone(t.utcoffset())
            self.assertEqual(t.isoformat(), "12:30:00")
        u = time(12, 30, tzinfo=ZUTC)
        self.assertEqual((u.utcoffset(), u.isoformat()), (hours(0), "12:30:00+00:00"))

    def test_zone_from_a_file(self):
        with _zone_file("Europe/London") as f:
            z = zoneinfo.ZoneInfo.from_file(f, key="Mine/London")
        d = datetime(2024, 7, 1, 12, tzinfo=z)
        for _ in range(N):
            got = (d.utcoffset(), d.tzname(), d.astimezone(UTC).hour)
        self.assertEqual(got, (hours(1), "BST", 11))


def _zone_file(key):
    import importlib.resources
    import os

    for root in zoneinfo.TZPATH:
        path = os.path.join(root, *key.split("/"))
        if os.path.isfile(path):
            return open(path, "rb")
    return importlib.resources.files("tzdata.zoneinfo." + key.rsplit("/", 1)[0].replace("/", ".")).joinpath(key.rsplit("/", 1)[1]).open("rb")


if __name__ == "__main__":
    unittest.main()
