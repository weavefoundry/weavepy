"""`cls(*args)` of a natively served class (as `_strptime` builds its
result with `cls(*args)`) and of classes with a native constructor of
their own: the values, a subclass, bad arguments' errors, list spreads,
and a callee that changes between calls at one site."""

import collections
import datetime
import decimal
import itertools
import unittest


def build(cls, args):
    return cls(*args)


class SpreadNativeClasses(unittest.TestCase):
    def test_datetime(self):
        for i in range(3000):
            args = (2024, 1 + i % 12, 1 + i % 28, i % 24, i % 60, i % 60, i)
            got = build(datetime.datetime, args)
            self.assertEqual(got, datetime.datetime(*args))
            self.assertEqual(got.microsecond, i)
        self.assertEqual(build(datetime.date, [2020, 2, 29]), datetime.date(2020, 2, 29))
        self.assertEqual(build(datetime.time, ()), datetime.time())
        self.assertEqual(
            build(datetime.timedelta, (1, 2, 3)), datetime.timedelta(days=1, seconds=2, microseconds=3)
        )

    def test_subclass(self):
        class Stamp(datetime.datetime):
            def label(self):
                return "stamp %d" % self.year

        class Made(datetime.date):
            def __new__(cls, *args):
                self = super().__new__(cls, *args)
                self.extra = "made"
                return self

        for i in range(1500):
            s = build(Stamp, (2000 + i % 30, 1, 2))
            self.assertIs(type(s), Stamp)
            self.assertEqual(s.label(), "stamp %d" % (2000 + i % 30))
            m = build(Made, (2001, 2, 3))
            self.assertIs(type(m), Made)
            self.assertEqual(m.extra, "made")

    def test_errors(self):
        for i in range(1000):
            with self.assertRaises(ValueError):
                build(datetime.datetime, (2024, 13, 1))
            with self.assertRaises(TypeError):
                build(datetime.datetime, ("2024", 1, 1))
            with self.assertRaises(TypeError):
                build(datetime.date, (2024,))
            self.assertEqual(build(datetime.date, (2024, 5, 6)).day, 6)

    def test_other_native_classes(self):
        for i in range(1000):
            self.assertEqual(build(decimal.Decimal, ("1.%d" % i,)), decimal.Decimal("1.%d" % i))
            d = build(collections.defaultdict, (list,))
            d["k"].append(i)
            self.assertEqual(d, {"k": [i]})
            self.assertEqual(list(build(itertools.chain, ([1], (2,), "a"))), [1, 2, "a"])
            self.assertEqual(
                list(build(itertools.product, [[0, 1], "ab"])),
                [(0, "a"), (0, "b"), (1, "a"), (1, "b")],
            )
            self.assertEqual(list(build(itertools.repeat, ("x", 2))), ["x", "x"])

    def test_callee_changes_at_site(self):
        classes = [datetime.date, collections.OrderedDict, decimal.Decimal, tuple, dict]
        argsets = [(2024, 1, 2), ([("a", 1)],), ("2.5",), ([1, 2],), ([("b", 2)],)]
        want = [
            datetime.date(2024, 1, 2),
            collections.OrderedDict(a=1),
            decimal.Decimal("2.5"),
            (1, 2),
            {"b": 2},
        ]
        for i in range(2500):
            k = i % 5
            self.assertEqual(build(classes[k], argsets[k]), want[k])

    def test_items_released(self):
        import gc
        import weakref

        class Tz(datetime.tzinfo):
            def utcoffset(self, dt):
                return datetime.timedelta(0)

        for _ in range(300):
            tz = Tz()
            r = weakref.ref(tz)
            dt = build(datetime.datetime, (2024, 1, 1, 0, 0, 0, 0, tz))
            self.assertIs(dt.tzinfo, tz)
            del tz
            self.assertIsNotNone(r())
            del dt
            gc.collect()
            self.assertIsNone(r())


if __name__ == "__main__":
    unittest.main()
