"""Compiled reads of a native datetime value's fields, taken first.

A `timedelta`, `date`, `time`, or `datetime` field read from compiled code
goes to the value's packed state ahead of the other attribute lanes, from a
local and from a temporary. Each case runs hot and must agree with CPython:
plain values, a subclass that overrides a field with a property, one that
overrides `__getattribute__`, one with an instance dict, and a missing
attribute.
"""

import datetime
import unittest

N = 3000


class TD(datetime.timedelta):
    @property
    def days(self):
        return -1


class Spy(datetime.date):
    def __getattribute__(self, name):
        if name == "year":
            return 1
        return super().__getattribute__(name)


class Loose(datetime.time):
    pass


class NativeFieldFirstTests(unittest.TestCase):
    def test_plain_values(self):
        a = datetime.date(2024, 1, 2)
        b = datetime.date(2023, 5, 6)
        t = datetime.time(3, 4, 5, 6)
        dt = datetime.datetime(2024, 1, 2, 3, 4, 5)

        def run():
            out = None
            for i in range(N):
                td = a - b
                out = (
                    td.days,
                    (a - b).days,
                    (dt - dt).seconds,
                    td.microseconds,
                    a.year + a.month + a.day,
                    (t.hour, t.minute, t.second, t.microsecond, t.tzinfo, t.fold),
                    (dt.year, dt.hour),
                )
            return out

        self.assertEqual(
            run(), (241, 241, 0, 0, 2027, (3, 4, 5, 6, None, 0), (2024, 3))
        )

    def test_overrides(self):
        td = TD(days=3)
        s = Spy(2024, 1, 2)
        lo = Loose(1, 2)
        lo.extra = 9

        def run():
            out = None
            for i in range(N):
                out = (
                    td.days,
                    TD(days=4).days,
                    td.seconds,
                    s.year,
                    Spy(2020, 3, 4).year,
                    s.month,
                    lo.hour,
                    lo.extra,
                )
            return out

        self.assertEqual(run(), (-1, -1, 0, 1, 1, 1, 1, 9))

    def test_missing(self):
        td = datetime.timedelta(1)

        def run():
            n = 0
            for i in range(N):
                try:
                    td.nope
                except AttributeError:
                    n += 1
            return n

        self.assertEqual(run(), N)


if __name__ == "__main__":
    unittest.main()
