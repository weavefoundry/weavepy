"""Keyword calls of builtin methods whose keywords name the next
positional parameters, run as the positional call, and `datetime`'s
`isoformat` keywords."""

import datetime
import unittest

N = 300


def repeat(f):
    """`f()` run often enough for compiled code to take the call; every
    result must be the first one."""
    first = f()
    for _ in range(N):
        r = f()
        if r != first or type(r) is not type(first):
            raise AssertionError((first, r))
    return first


def raises(f):
    """The class and message of what `f()` raises, the same every time."""
    seen = None
    for _ in range(N // 10):
        try:
            f()
        except Exception as e:
            got = (type(e), str(e))
        else:
            raise AssertionError("no error")
        if seen is not None and got != seen:
            raise AssertionError((seen, got))
        seen = got
    return seen


class Sub(str):
    pass


class StrTests(unittest.TestCase):
    def test_split(self):
        s = "a,b,,c"
        self.assertEqual(repeat(lambda: s.split(sep=",")), ["a", "b", "", "c"])
        self.assertEqual(repeat(lambda: s.split(",", maxsplit=1)), ["a", "b,,c"])
        self.assertEqual(repeat(lambda: s.split(sep=",", maxsplit=2)), ["a", "b", ",c"])
        # (A gap: `sep` omitted, `maxsplit` given.)
        self.assertEqual(repeat(lambda: "a b  c".split(maxsplit=1)), ["a", "b  c"])
        self.assertEqual(repeat(lambda: s.rsplit(",", maxsplit=1)), ["a,b,", "c"])
        self.assertEqual(repeat(lambda: s.rsplit(sep=",")), ["a", "b", "", "c"])
        # (Out of order.)
        self.assertEqual(repeat(lambda: s.split(maxsplit=1, sep=",")), ["a", "b,,c"])
        self.assertEqual(repeat(lambda: Sub("x,y").split(sep=",")), ["x", "y"])

    def test_replace_splitlines_encode_expandtabs(self):
        s = "a,b,c"
        self.assertEqual(repeat(lambda: s.replace(",", ";", count=1)), "a;b,c")
        self.assertEqual(repeat(lambda: s.replace(",", ";", count=0)), "a,b,c")
        self.assertEqual(repeat(lambda: s.replace(",", ";", count=-1)), "a;b;c")
        self.assertEqual(repeat(lambda: "x\ny\r\n".splitlines(keepends=True)), ["x\n", "y\r\n"])
        self.assertEqual(repeat(lambda: "x\ny".splitlines(keepends=False)), ["x", "y"])
        self.assertEqual(repeat(lambda: "hé".encode(encoding="utf-8")), b"h\xc3\xa9")
        self.assertEqual(repeat(lambda: "hé".encode("ascii", errors="replace")), b"h?")
        self.assertEqual(repeat(lambda: "hé".encode(encoding="ascii", errors="ignore")), b"h")
        self.assertEqual(repeat(lambda: "hé".encode(errors="strict")), b"h\xc3\xa9")
        self.assertEqual(repeat(lambda: "a\tb".expandtabs(tabsize=4)), "a   b")

    def test_errors(self):
        s = "a,b"
        self.assertIs(raises(lambda: s.split(sep=1))[0], TypeError)
        self.assertIs(raises(lambda: s.replace("a", "b", count="x"))[0], TypeError)
        self.assertIs(raises(lambda: s.split(bogus=1))[0], TypeError)
        self.assertIs(raises(lambda: s.split(",", sep=","))[0], TypeError)
        self.assertIs(raises(lambda: s.rsplit(",", 1, maxsplit=1))[0], TypeError)
        self.assertEqual(
            raises(lambda: s.rsplit(",", maxsplit=1, sep=",")),
            (TypeError, "rsplit() takes at most 2 arguments (3 given)"),
        )
        self.assertEqual(
            raises(lambda: s.split(sep=",", maxsplit=1, foo=2)),
            (TypeError, "split() takes at most 2 keyword arguments (3 given)"),
        )
        self.assertEqual(
            raises(lambda: s.split(",", foo=2)),
            (TypeError, "split() got an unexpected keyword argument 'foo'"),
        )
        self.assertEqual(
            raises(lambda: s.split(",", sep=",")),
            (TypeError, "argument for split() given by name ('sep') and position (1)"),
        )
        self.assertEqual(
            raises(lambda: b"a".split(b",", sep=b",")),
            (TypeError, "argument for split() given by name ('sep') and position (1)"),
        )
        self.assertIs(raises(lambda: s.encode(encoding="no-such-codec"))[0], LookupError)
        self.assertIs(raises(lambda: "é".encode(encoding="ascii"))[0], UnicodeEncodeError)
        self.assertIs(raises(lambda: s.replace(old="a", new="b"))[0], TypeError)


class BytesTests(unittest.TestCase):
    def test_bytes(self):
        b = b"a,b,c"
        self.assertEqual(repeat(lambda: b.split(sep=b",")), [b"a", b"b", b"c"])
        self.assertEqual(repeat(lambda: b.rsplit(b",", maxsplit=1)), [b"a,b", b"c"])
        self.assertEqual(repeat(lambda: b.decode(encoding="ascii")), "a,b,c")
        self.assertEqual(repeat(lambda: b"\xff".decode("utf-8", errors="replace")), "�")
        self.assertEqual(repeat(lambda: b"\xffa".decode(errors="ignore")), "a")
        self.assertEqual(repeat(lambda: b.translate(None, delete=b",")), b"abc")
        self.assertEqual(repeat(lambda: b"x\ny\n".splitlines(keepends=True)), [b"x\n", b"y\n"])
        self.assertEqual(repeat(lambda: b"a\tb".expandtabs(tabsize=2)), b"a b")

    def test_bytearray(self):
        ba = bytearray(b"a,b")
        self.assertEqual(repeat(lambda: ba.split(sep=b",")), [bytearray(b"a"), bytearray(b"b")])
        self.assertEqual(repeat(lambda: ba.decode(encoding="ascii")), "a,b")
        self.assertEqual(repeat(lambda: ba.translate(None, delete=b",")), bytearray(b"ab"))

    def test_errors(self):
        self.assertIs(raises(lambda: b"a".split(sep="a"))[0], TypeError)
        self.assertIs(raises(lambda: b"\xff".decode(encoding="ascii"))[0], UnicodeDecodeError)


class IntTests(unittest.TestCase):
    def test_to_bytes(self):
        self.assertEqual(repeat(lambda: (258).to_bytes(4, byteorder="big")), b"\x00\x00\x01\x02")
        self.assertEqual(repeat(lambda: (258).to_bytes(length=2, byteorder="little")), b"\x02\x01")
        self.assertEqual(repeat(lambda: (-2).to_bytes(2, "big", signed=True)), b"\xff\xfe")
        self.assertEqual(repeat(lambda: (-2).to_bytes(2, byteorder="big", signed=True)), b"\xff\xfe")
        big = 2**100 + 5
        self.assertEqual(repeat(lambda: big.to_bytes(13, byteorder="big")), big.to_bytes(13, "big"))
        self.assertEqual(repeat(lambda: True.to_bytes(1, byteorder="big")), b"\x01")

    def test_errors(self):
        self.assertIs(raises(lambda: (300).to_bytes(1, byteorder="big"))[0], OverflowError)
        self.assertIs(raises(lambda: (1).to_bytes(1, byteorder="middle"))[0], ValueError)
        self.assertIs(raises(lambda: (-1).to_bytes(1, byteorder="big"))[0], OverflowError)


class DatetimeIsoformatTests(unittest.TestCase):
    def test_datetime(self):
        d = datetime.datetime(2020, 1, 2, 3, 4, 5, 678901)
        self.assertEqual(repeat(lambda: d.isoformat(sep=" ")), "2020-01-02 03:04:05.678901")
        self.assertEqual(repeat(lambda: d.isoformat(timespec="seconds")), "2020-01-02T03:04:05")
        self.assertEqual(repeat(lambda: d.isoformat(" ", timespec="minutes")), "2020-01-02 03:04")
        self.assertEqual(
            repeat(lambda: d.isoformat(sep="_", timespec="milliseconds")),
            "2020-01-02_03:04:05.678",
        )
        self.assertEqual(repeat(lambda: d.isoformat(timespec="hours")), "2020-01-02T03")
        self.assertEqual(
            repeat(lambda: d.isoformat(timespec="microseconds", sep="T")),
            "2020-01-02T03:04:05.678901",
        )
        self.assertEqual(repeat(lambda: d.replace(microsecond=0).isoformat(timespec="auto")),
                         "2020-01-02T03:04:05")
        tz = datetime.timezone(datetime.timedelta(hours=2, minutes=30))
        a = datetime.datetime(2020, 1, 2, 3, 4, 5, tzinfo=tz)
        self.assertEqual(repeat(lambda: a.isoformat(sep=" ", timespec="seconds")),
                         "2020-01-02 03:04:05+02:30")
        self.assertEqual(str(d), "2020-01-02 03:04:05.678901")

    def test_time(self):
        t = datetime.time(3, 4, 5, 678901)
        self.assertEqual(repeat(lambda: t.isoformat(timespec="minutes")), "03:04")
        self.assertEqual(repeat(lambda: t.isoformat(timespec="milliseconds")), "03:04:05.678")
        self.assertEqual(repeat(lambda: t.isoformat("seconds")), "03:04:05")
        self.assertEqual(repeat(lambda: t.isoformat()), "03:04:05.678901")
        self.assertEqual(repeat(lambda: str(t)), "03:04:05.678901")
        tz = datetime.timezone(datetime.timedelta(hours=-5))
        a = datetime.time(3, 4, 5, tzinfo=tz)
        self.assertEqual(repeat(lambda: a.isoformat(timespec="hours")), "03-05:00")

    def test_errors(self):
        d = datetime.datetime(2020, 1, 2)
        t = datetime.time(1, 2)
        self.assertIs(raises(lambda: d.isoformat(timespec="bogus"))[0], ValueError)
        self.assertIs(raises(lambda: d.isoformat(sep=None))[0], TypeError)
        self.assertIs(raises(lambda: d.isoformat(sep="ab"))[0], TypeError)
        self.assertIs(raises(lambda: t.isoformat(timespec="bogus"))[0], ValueError)
        self.assertIs(raises(lambda: d.isoformat(bogus=1))[0], TypeError)

    def test_replace(self):
        d = datetime.datetime(2020, 1, 2, 3, 4, 5)
        self.assertEqual(repeat(lambda: d.replace(hour=7)), datetime.datetime(2020, 1, 2, 7, 4, 5))
        self.assertEqual(repeat(lambda: d.replace(2021, day=9)), datetime.datetime(2021, 1, 9, 3, 4, 5))
        tz = datetime.timezone.utc
        a = d.replace(tzinfo=tz)
        self.assertIs(repeat(lambda: a.replace(tzinfo=None)).tzinfo, None)
        self.assertIs(repeat(lambda: a.replace(hour=1)).tzinfo, tz)
        self.assertEqual(
            repeat(lambda: d.replace(hour=0, minute=0, second=0, microsecond=0)),
            datetime.datetime(2020, 1, 2),
        )
        self.assertEqual(repeat(lambda: d.replace(microsecond=7)).microsecond, 7)
        self.assertEqual(repeat(lambda: d.replace(day=9, year=2022)), datetime.datetime(2022, 1, 9, 3, 4, 5))
        self.assertEqual(repeat(lambda: d.replace(fold=1)).fold, 1)
        self.assertEqual(repeat(lambda: d.replace(hour=2, fold=1)).fold, 1)
        self.assertEqual(repeat(lambda: d.replace(tzinfo=tz).utcoffset()), datetime.timedelta(0))
        self.assertIs(raises(lambda: d.replace(hour=25))[0], ValueError)
        self.assertIs(raises(lambda: d.replace(hour="x"))[0], TypeError)
        self.assertIs(raises(lambda: d.replace(bogus=1))[0], TypeError)
        self.assertIs(raises(lambda: d.replace(2020, year=2021))[0], TypeError)
        day = datetime.date(2020, 5, 17)
        self.assertEqual(repeat(lambda: day.replace(day=1)), datetime.date(2020, 5, 1))
        self.assertEqual(repeat(lambda: day.replace(month=2, day=3)), datetime.date(2020, 2, 3))
        self.assertEqual(repeat(lambda: day.replace(2021, day=4)), datetime.date(2021, 5, 4))
        self.assertIs(raises(lambda: day.replace(month=13))[0], ValueError)

    def test_astimezone(self):
        utc = datetime.timezone.utc
        plus2 = datetime.timezone(datetime.timedelta(hours=2))
        a = datetime.datetime(2020, 1, 2, 3, 4, 5, tzinfo=utc)
        self.assertEqual(repeat(lambda: a.astimezone(tz=plus2)),
                         datetime.datetime(2020, 1, 2, 5, 4, 5, tzinfo=plus2))
        self.assertIs(repeat(lambda: a.astimezone(tz=plus2)).tzinfo, plus2)
        self.assertEqual(repeat(lambda: a.astimezone(tz=None)), a.astimezone())
        self.assertIs(raises(lambda: a.astimezone(tz=5))[0], TypeError)


if __name__ == "__main__":
    unittest.main()
