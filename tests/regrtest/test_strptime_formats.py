"""datetime.strptime, date.strptime, and time.strptime against the regular
expressions of `_strptime`, over many formats and texts."""

import _strptime
import random
import time
import unittest
import warnings
from datetime import date, datetime, timedelta, timezone

DIRECTIVES = ["%Y", "%y", "%m", "%d", "%H", "%I", "%M", "%S", "%f", "%z",
              "%a", "%A", "%b", "%B", "%p", "%T", "%R", "%e", "%%", "%j",
              "%w", "%U", "%k"]
BETWEEN = ["-", "/", ":", " ", "  ", "", "", "T", ".", ",", "x", "+", "("]
FORMATS = [
    "%Y-%m-%d", "%Y-%m-%d %H:%M:%S", "%Y-%m-%dT%H:%M:%S", "%d/%m/%Y",
    "%Y-%m-%dT%H:%M:%S.%f%z", "%Y%m%d%H%M%S", "%d %b %Y", "%b %d, %Y",
    "%a, %d %b %Y %H:%M:%S %z", "%d/%b/%Y:%H:%M:%S %z", "%I:%M %p",
    "%a %b %d %H:%M:%S %Y", "%m/%d/%y %I:%M%p", "%Y", "%A, %B %d, %Y",
]


def outcome(f, *args):
    try:
        with warnings.catch_warnings():
            warnings.simplefilter("ignore")
            r = f(*args)
        return repr(r), type(r)
    except Exception as e:
        return type(e), str(e)


class StrptimeTest(unittest.TestCase):
    def check(self, text, format):
        self.assertEqual(
            outcome(datetime.strptime, text, format),
            outcome(_strptime._strptime_datetime_datetime, datetime, text,
                    format), (text, format))
        self.assertEqual(
            outcome(date.strptime, text, format),
            outcome(_strptime._strptime_datetime_date, date, text, format),
            (text, format))
        got = outcome(time.strptime, text, format)
        want = outcome(_strptime._strptime_time, text, format)
        self.assertEqual(got, want, (text, format))

    def test_known(self):
        for text, format, want in [
            ("2024-01-02", "%Y-%m-%d", (2024, 1, 2)),
            ("2024-1-2", "%Y-%m-%d", (2024, 1, 2)),
            ("2024-02-29 23:59:59", "%Y-%m-%d %H:%M:%S",
             (2024, 2, 29, 23, 59, 59)),
            ("Jan  5, 1999", "%b %d, %Y", (1999, 1, 5)),
            ("12:30 AM", "%I:%M %p", (1900, 1, 1, 0, 30)),
            ("12:30 pm", "%I:%M %p", (1900, 1, 1, 12, 30)),
            ("20240102030405", "%Y%m%d%H%M%S", (2024, 1, 2, 3, 4, 5)),
            ("1.5", "%S.%f", (1900, 1, 1, 0, 0, 1, 500000)),
            ("70 1", "%y %m", (1970, 1, 1)),
            ("68 1", "%y %m", (2068, 1, 1)),
            ("SUNDAY, march 3, 2024", "%A, %B %d, %Y", (2024, 3, 3)),
        ]:
            for _ in range(3):
                self.assertEqual(datetime.strptime(text, format),
                                 datetime(*want), (text, format))
            self.check(text, format)

    def test_offsets(self):
        f = "%Y-%m-%dT%H:%M:%S%z"
        for text, offset in [("Z", 0), ("+0000", 0), ("+01:30", 90),
                             ("-0800", -480), ("-00:05", -5)]:
            d = datetime.strptime("2024-01-02T03:04:05" + text, f)
            self.assertEqual(d.tzinfo, timezone(timedelta(minutes=offset)))
            self.assertEqual(d.utcoffset(), timedelta(minutes=offset))
        self.assertIs(datetime.strptime("Z", "%z").tzinfo, timezone.utc)
        for text in ("+01:30:15", "+013015.25", "+0130:15", "z", "+0199",
                     "+1", "+01:3", "-23:59", "-2359", "+2400"):
            self.check(text, "%z")

    def test_errors(self):
        for text, format in [
            ("2024-13-01", "%Y-%m-%d"), ("2023-02-29", "%Y-%m-%d"),
            ("2024-01-02x", "%Y-%m-%d"), ("", "%Y"), ("0000-01-01",
            "%Y-%m-%d"), ("2024", "%Q"), ("2024", "%Y%Y"), ("5", "%"),
            ("23:59:60", "%H:%M:%S"), ("23:59:61", "%H:%M:%S"),
            ("\u0661", "%d"), ("2024-01-02", "%Y-%m-%d "),
        ]:
            self.check(text, format)
        with self.assertRaises(TypeError):
            datetime.strptime(b"2024", "%Y")
        with self.assertRaises(TypeError):
            datetime.strptime("2024")

    def test_a_subclass(self):
        class D(datetime):
            pass

        d = D.strptime("2024-01-02", "%Y-%m-%d")
        self.assertIs(type(d), D)
        self.assertEqual(d, datetime(2024, 1, 2))

    def test_random(self):
        rng = random.Random(162)
        for _ in range(3000):
            if rng.random() < .5:
                format = rng.choice(FORMATS)
            else:
                format = "".join(
                    rng.choice(DIRECTIVES) + rng.choice(BETWEEN)
                    for _ in range(rng.randrange(1, 6)))
            when = datetime(rng.randrange(1, 10000), rng.randrange(1, 13),
                            rng.randrange(1, 29), rng.randrange(24),
                            rng.randrange(60), rng.randrange(60),
                            rng.choice([0, 5, 123456, 120000]),
                            rng.choice([None, timezone.utc, timezone(
                                timedelta(minutes=rng.randrange(-700, 700)))]))
            text = when.strftime(format.replace("%Y", "%04d" % when.year)
                                 .replace("%k", "%H"))
            if rng.random() < .4 and text:
                i = rng.randrange(len(text))
                text = text[:i] + rng.choice(
                    ["", " ", "0", "9", "a", "-", text[i] * 2,
                     text[i].swapcase()]) + text[i + 1:]
            self.check(text, format)


if __name__ == "__main__":
    unittest.main()
