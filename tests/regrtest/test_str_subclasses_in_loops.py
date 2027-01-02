"""Instances of classes over str, bytes, int and float, as loops, %,
str.format(**d) and 'in' read them, warm enough to compile."""

import enum
import unittest


class S(str):
    pass


class B(bytes):
    pass


class I(int):
    pass


class F(float):
    pass


class Own(str):
    def __iter__(self):
        return iter(["own"])

    def __str__(self):
        return "own str"

    def __repr__(self):
        return "own repr"

    def __format__(self, spec):
        return "own format " + spec

    def __eq__(self, other):
        return other == "anything"

    __hash__ = str.__hash__


class OwnInt(int):
    def __str__(self):
        return "own int"

    def __repr__(self):
        return "own int repr"


class Color(enum.IntEnum):
    RED = 1


class Word(enum.StrEnum):
    HI = "hi"


class Mixed(int, enum.Enum):
    ONE = 1


def walk(x):
    out = []
    for c in x:
        out.append(c)
    return out


def percent(t, x):
    return t % x


def spread(t, d):
    return t.format(**d)


def among(x, xs):
    return x in xs


class LoopsTest(unittest.TestCase):
    def each(self, f, *args):
        first = f(*args)
        for _ in range(300):
            got = f(*args)
        self.assertEqual(got, first)
        self.assertIs(type(got), type(first))
        return got

    def test_walk(self):
        self.assertEqual(self.each(walk, S("abc")), ["a", "b", "c"])
        self.assertEqual(self.each(walk, S("")), [])
        self.assertEqual(self.each(walk, S("a\u20ac\U0001f600")),
                         ["a", "\u20ac", "\U0001f600"])
        self.assertEqual(self.each(walk, B(b"ab")), [97, 98])
        self.assertEqual(self.each(walk, Own("abc")), ["own"])
        self.assertEqual(self.each(walk, Word.HI), ["h", "i"])
        for c in walk(S("abc")):
            self.assertIs(type(c), str)
        with self.assertRaises(TypeError):
            walk(I(3))

    def test_percent_s(self):
        e = self.assertEqual
        e(self.each(percent, "/p/%s/x", S("abc")), "/p/abc/x")
        e(self.each(percent, "%s", Own("abc")), "own str")
        e(self.each(percent, "%r", Own("abc")), "own repr")
        e(self.each(percent, "%r", S("abc")), "'abc'")
        e(self.each(percent, "%s", I(7)), "7")
        e(self.each(percent, "%s", OwnInt(7)), "own int")
        e(self.each(percent, "%r", OwnInt(7)), "own int repr")
        e(self.each(percent, "%s", Color.RED), "1")
        e(self.each(percent, "%s", Word.HI), "hi")
        e(self.each(percent, "%s", Mixed.ONE), "Mixed.ONE")
        e(self.each(percent, "%5s|%-5s", (S("ab"), S("cd"))), "   ab|cd   ")
        e(self.each(percent, "%.1s", (S("ab"),)), "a")
        e(self.each(percent, "%%", ()), "%")

    def test_percent_numbers(self):
        e = self.assertEqual
        e(self.each(percent, "%d", I(7)), "7")
        e(self.each(percent, "%d", OwnInt(7)), "7")
        e(self.each(percent, "%d", Mixed.ONE), "1")
        e(self.each(percent, "%d", Color.RED), "1")
        e(self.each(percent, "%03d", I(7)), "007")
        e(self.each(percent, "%x %X %o", (I(255), I(255), I(8))), "ff FF 10")
        e(self.each(percent, "%#x", I(255)), "0xff")
        e(self.each(percent, "%.2f", F(1.5)), "1.50")
        e(self.each(percent, "%.2f", I(3)), "3.00")
        e(self.each(percent, "%g %e", (F(1.5), F(1.5))), "1.5 1.500000e+00")
        e(self.each(percent, "%d %s", (F(2.5), F(2.5))), "2 2.5")
        e(self.each(percent, "%d", I(10 ** 30)), "1" + "0" * 30)
        e(self.each(percent, "%c", I(65)), "A")
        e(self.each(percent, "%*d", (4, I(7))), "   7")
        e(self.each(percent, "%(a)s %(b)d", {"a": S("x"), "b": I(2)}), "x 2")
        for _ in range(100):
            with self.assertRaises(TypeError):
                percent("%d", S("x"))
            with self.assertRaises(TypeError):
                percent("%x", F(1.5))
            with self.assertRaises(TypeError):
                percent("%s %s", S("x"))
            with self.assertRaises(TypeError):
                percent("x", S("x"))

    def test_format(self):
        e = self.assertEqual
        e(self.each(spread, "/p/{a}/x", {"a": S("abc")}), "/p/abc/x")
        e(self.each(spread, "{a:>5}", {"a": S("abc")}), "  abc")
        e(self.each(spread, "{a!r}", {"a": S("abc")}), "'abc'")
        e(self.each(spread, "{a}", {"a": Own("abc")}), "own format ")
        e(self.each(spread, "{a:>5}", {"a": Own("abc")}), "own format >5")
        e(self.each(spread, "{a!s:>9}", {"a": Own("abc")}), "  own str")
        e(self.each(spread, "{a:03d}{b:.1f}", {"a": I(7), "b": F(2)}),
          "0072.0")
        e(self.each(spread, "{a}", {"a": OwnInt(7)}), "own int")
        e(self.each(spread, "{a:d}", {"a": OwnInt(7)}), "7")
        e(self.each(spread, "{a} {b} {c}",
                    {"a": Color.RED, "b": Word.HI, "c": Mixed.ONE}),
          "1 hi " + format(Mixed.ONE))
        e(self.each(spread, "{a[0]}{a.real}{{}}", {"a": R()}), "zero5{}")
        e(self.each(spread, "{a[x]}", {"a": Passes()}), "x")
        e(self.each("{0[3]}{0[x y]}".format, Passes()), "3x y")
        e(self.each("{a[-1]}".format_map, {"a": Passes()}), "-1")
        e(self.each("{0[a][b]}".format, {"a": {"b": 5}}), "5")
        e(self.each("{0[1]}".format, Third([1, 2])), "3")
        for _ in range(100):
            with self.assertRaises(ValueError):
                spread("{a:d}", {"a": S("abc")})
            with self.assertRaises(KeyError):
                spread("{b}", {"a": S("abc")})

    def test_in(self):
        e = self.assertIs
        e(self.each(among, S("abc"), ("z", "abc")), True)
        e(self.each(among, S("abc"), ["z", "ab"]), False)
        e(self.each(among, "abc", (S("z"), S("abc"))), True)
        e(self.each(among, Own("abc"), ("abc", "z")), False)
        e(self.each(among, Own("abc"), ("z", "anything")), True)
        e(self.each(among, "anything", [Own("abc")]), True)
        e(self.each(among, S("7"), (7, b"7", None, 7.0)), False)
        e(self.each(among, I(7), ("7", 7.0)), True)


class R:
    real = 5

    def __getitem__(self, i):
        return "zero"


class Passes:
    def __getitem__(self, i):
        return i


class Third(list):
    def __getitem__(self, i):
        return 3


if __name__ == "__main__":
    unittest.main()
