"""Importing decimal compiles no regular expression and pulls in neither
re nor locale, and importing zoneinfo doesn't pull in calendar: each
arrives when something asks for it (a format specification, a locale's
grouping), and what the modules compute stays CPython's."""
import io
import struct
import sys

before = set(sys.modules)
import decimal
from decimal import Decimal, ROUND_HALF_EVEN, ROUND_HALF_UP, ROUND_05UP

for name in ("re", "locale"):
    if name not in before:
        assert name not in sys.modules, name

class Money(Decimal):
    pass


def make(cls, text):
    """A `cls` from a plain numeric string (a subclass by way of the
    type, which reads the string)."""
    return cls(Decimal(text))


# Plain numeric strings and the bare special values.
got = [str(Decimal(t)) for t in ("0", "-0", "1.25", "+7.", ".5", "1e-7",
                                 "NaN", "-Inf", "+Infinity", "snan", "-nan")]
assert got == ["0", "-0", "1.25", "7", "0.5", "1E-7", "NaN", "-Infinity",
               "Infinity", "sNaN", "-NaN"], got


# Arithmetic and rounding, the halves and the all-zero tails among them.
def rounded(cls, mode):
    cents = make(cls, "0.01")
    return [
        str(make(cls, t).quantize(cents, rounding=mode))
        for t in ("2.675", "2.665", "2.6650", "2.66501", "-1.005", "0.004",
                  "1.0000", "9.995")
    ]


for cls in (Decimal, Money):
    assert rounded(cls, ROUND_HALF_EVEN) == [
        "2.68", "2.66", "2.66", "2.67", "-1.00", "0.00", "1.00", "10.00",
    ], rounded(cls, ROUND_HALF_EVEN)
    assert rounded(cls, ROUND_HALF_UP) == [
        "2.68", "2.67", "2.67", "2.67", "-1.01", "0.00", "1.00", "10.00",
    ], rounded(cls, ROUND_HALF_UP)
    assert rounded(cls, ROUND_05UP) == [
        "2.67", "2.66", "2.66", "2.66", "-1.01", "0.01", "1.00", "9.99",
    ], rounded(cls, ROUND_05UP)
    assert str(cls(1) / cls(7)) == "0.1428571428571428571428571429"
    assert str(make(cls, "2.5").to_integral_value()) == "2"
    assert round(make(cls, "3.5")) == 4 and round(make(cls, "2.5")) == 2
    assert str(round(make(cls, "1.2350"), 2)) == "1.24"
    assert str(make(cls, "123.456").sqrt())[:12] == "11.111075555"
    assert make(cls, "NaN").is_nan()
    assert make(cls, "-Inf") < make(cls, "Inf")
    with decimal.localcontext() as ctx:
        ctx.prec = 5
        assert str(make(cls, "1.234565") + 0) == "1.2346"
        assert str(make(cls, "1.234550") + 0) == "1.2346"
        assert str(make(cls, "1.234450") + 0) == "1.2344"
        ctx.rounding = decimal.ROUND_HALF_DOWN
        assert str(make(cls, "1.234550") + 0) == "1.2345"
        assert str(make(cls, "1.234551") + 0) == "1.2346"
        ctx.rounding = decimal.ROUND_DOWN
        assert str(make(cls, "-1.234599") + 0) == "-1.2345"
        ctx.rounding = decimal.ROUND_UP
        assert str(make(cls, "1.234500") + 0) == "1.2345"
        assert str(make(cls, "1.234501") + 0) == "1.2346"

for name in ("re", "locale"):
    if name not in before:
        assert name not in sys.modules, name

# Strings of every other shape (these may compile the module's patterns,
# as the format specifications after them may).
TEXTS = [
    "-.75E+3", "1_000.5", " 12 ", "Inf", "-Infinity", "NaN", "-nan12",
    "sNaN", "snan004", "00012.3400", "+1_2.3_4e1_0",
]
for cls in (Decimal, Money):
    got = [str(cls(t)) for t in TEXTS]
    assert got == [
        "-7.5E+2", "1000.5", "12", "Infinity", "-Infinity", "NaN",
        "-NaN12", "sNaN", "sNaN4", "12.3400", "1.234E+11",
    ], got
    for bad in ("", "1..2", "e5", "--1", "1 2", "0x10", "in", "nanx"):
        try:
            cls(bad)
        except decimal.InvalidOperation:
            pass
        else:
            raise AssertionError(bad)

d = Decimal("1234567.891")
got = [
    format(d, ""), format(d, ".2f"), format(d, ","), format(d, ",.1f"),
    format(d, "_.2f"), format(d, ">20.3f"), format(d, "*^+20.1f"),
    format(d, "020.2f"), format(d, ".3e"), format(d, ".4E"), format(d, "g"),
    format(Decimal("0.125"), ".1%"), format(Decimal("-0.0"), "z.1f"),
    format(Decimal("-0.0"), ".1f"), format(Decimal("7"), "#.0f"),
    format(Decimal("NaN"), ">6"), format(Decimal("-Inf"), "08"),
    format(Money("12.5"), "=+9.2f"), f"{Decimal('1e6'):,f}",
    format(Decimal("5"), "<<4"),
]
assert got == [
    "1234567.891", "1234567.89", "1,234,567.891", "1,234,567.9",
    "1_234_567.89", "         1234567.891", "*****+1234567.9*****",
    "00000000001234567.89", "1.235e+6", "1.2346E+6", "1234567.891",
    "12.5%", "0.0", "-0.0", "7.", "   NaN", "-Infinity", "+   12.50",
    "1,000,000", "5<<<",
], got
for bad in (".", "+-5", "5.x", "<>5q", ",,", "z z", "10.2.3f"):
    try:
        format(d, bad)
    except ValueError:
        pass
    else:
        raise AssertionError(bad)
assert format(Decimal("1234.5"), "n") == "1234.5"
assert format(Decimal("1234567"), ",") == "1,234,567"

# zoneinfo.
before = set(sys.modules)
import zoneinfo
from datetime import datetime, timedelta

if "calendar" not in before:
    assert "calendar" not in sys.modules
# (CPython's copy of this one, its Python implementation, imports
# calendar.)
import zoneinfo._zoneinfo


def tzif(rule):
    """A zone with one fixed type and `rule` for every date."""
    block = struct.pack(">4s c 15x 6l", b"TZif", b"2", 0, 0, 0, 0, 1, 4)
    block += struct.pack(">lBB", 0, 0, 0) + b"UTC\x00"
    block64 = struct.pack(">4s c 15x 6l", b"TZif", b"2", 0, 0, 0, 0, 1, 4)
    block64 += struct.pack(">lBB", 0, 0, 0) + b"UTC\x00"
    return block + block64 + b"\n" + rule.encode("ascii") + b"\n"


RULES = [
    "EST5EDT,M3.2.0,M11.1.0",
    "CET-1CEST,M3.5.0,M10.5.0/3",
    "AEST-10AEDT,M10.1.0,M4.1.0/3",
    "XST3XDT,J60/0,J300/0",
    "XST3XDT,59/0,300/0",
    "XST-2XDT,M2.5.3/1:30,M9.4.6/23",
    "IST-2IDT,M3.4.4/26,M10.5.0",
]
YEARS = (1999, 2000, 2023, 2024, 2030, 2100, 2400, 9998)
STAMPS = [
    (m, day, h) for m in (1, 2, 3, 4, 6, 9, 10, 11, 12)
    for day in (1, 8, 14, 25, 28) for h in (0, 2, 12, 23)
]


def answers(cls):
    out = []
    for rule in RULES:
        zone = cls.from_file(io.BytesIO(tzif(rule)), key=rule)
        for year in YEARS:
            for m, day, h in STAMPS:
                when = datetime(year, m, day, h, 30, tzinfo=zone)
                off = when.utcoffset()
                out.append((off.days * 86400 + off.seconds,
                            when.dst().seconds, when.tzname()))
                back = (when.replace(tzinfo=None) - off).replace(
                    tzinfo=zoneinfo.ZoneInfo.from_file(
                        io.BytesIO(tzif("UTC0")), key="u"))
                local = back.astimezone(zone)
                out.append((local.hour, local.day, local.fold))
    return out


fast = answers(zoneinfo.ZoneInfo)
pure = answers(zoneinfo._zoneinfo.ZoneInfo)
assert fast == pure, [
    (i, a, b) for i, (a, b) in enumerate(zip(fast, pure)) if a != b][:5]
assert len(fast) == 2 * len(RULES) * len(YEARS) * len(STAMPS)
# Spot values: a leap day moves a rule that counts days from zero, not
# one that counts them from one; the fifth Sunday of a month is its last.
def offset(rule, *when):
    zone = zoneinfo.ZoneInfo.from_file(io.BytesIO(tzif(rule)), key=rule)
    return datetime(*when, tzinfo=zone).utcoffset() // timedelta(hours=1)

assert offset("XST3XDT,J60/0,J300/0", 2024, 2, 29, 12) == -3
assert offset("XST3XDT,J60/0,J300/0", 2024, 3, 1, 12) == -2
assert offset("XST3XDT,59/0,300/0", 2024, 2, 29, 12) == -2
assert offset("XST3XDT,59/0,300/0", 2023, 3, 1, 12) == -2
assert offset("XST3XDT,59/0,300/0", 2023, 2, 28, 12) == -2
assert offset("XST3XDT,59/0,300/0", 2023, 2, 27, 12) == -3
assert offset("XST3XDT,59/0,300/0", 2024, 2, 28, 12) == -2
assert offset("XST3XDT,J60/0,J300/0", 2023, 2, 28, 12) == -3
assert offset("EST5EDT,M3.2.0,M11.1.0", 2030, 3, 10, 12) == -4
assert offset("EST5EDT,M3.2.0,M11.1.0", 2030, 3, 9, 12) == -5
assert offset("CET-1CEST,M3.5.0,M10.5.0/3", 2100, 3, 28, 12) == 2
assert offset("CET-1CEST,M3.5.0,M10.5.0/3", 2100, 3, 27, 12) == 1
assert offset("CET-1CEST,M3.5.0,M10.5.0/3", 2400, 10, 29, 12) == 1
print("ok")
