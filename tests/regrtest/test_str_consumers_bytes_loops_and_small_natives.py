"""Strings taken apart by native consumers: list, tuple, set, frozenset,
sorted, min and max of a string's characters (ASCII text, text with wider
characters, the empty string), a string's iterator stepped by map, zip,
enumerate and next; the rightmost-match searches of str and bytes checked
against a plain scan; loops over bytes, bytearray and memoryview at one
site and at a site that sees many kinds of iterable; ascii() of plain
values; one-argument builtins refusing a second argument; the decimal
text of ints of up to 128 bits and past; math.factorial against a running
product; and timedelta.total_seconds() against the method's own formula."""

import unittest
from collections import Counter

HOT = 2000

TEXTS = [
    "",
    "a",
    "hello world",
    "The quick brown fox jumps over the lazy dog",
    "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaab",
    "na\u00efve caf\u00e9",
    "\u00e9",
    "x\u20acy\U0001f600z",
    "\x00\x7f\x80\xff",
    "abc" * 40,
    "\u4e2d\u6587 text \u4e2d",
]


def chars_of(s):
    out = []
    for k in range(len(s)):
        out.append(s[k])
    return out


class StrCharsTest(unittest.TestCase):
    def test_containers_of_characters(self):
        for _ in range(HOT // 20):
            for s in TEXTS:
                want = chars_of(s)
                self.assertEqual(list(s), want)
                self.assertEqual(tuple(s), tuple(want))
                self.assertEqual([*s], want)
                self.assertEqual(sorted(s), sorted(want))
                self.assertEqual(set(s), set(want))
                self.assertEqual(frozenset(s), frozenset(want))
                self.assertEqual(len(set(s)), len({c: 0 for c in want}))
                self.assertEqual(Counter(s), Counter(want))
                self.assertEqual(list(dict.fromkeys(s)), list(dict.fromkeys(want)))
                self.assertEqual("".join(list(s)), s)
                self.assertEqual("".join(reversed(s)), s[::-1])

    def test_characters_are_strings_of_one(self):
        for _ in range(HOT // 10):
            for s in TEXTS:
                for c in list(s):
                    self.assertIs(type(c), str)
                    self.assertEqual(len(c), 1)

    def test_min_and_max(self):
        for _ in range(HOT // 10):
            for s in TEXTS:
                want = chars_of(s)
                if not want:
                    with self.assertRaises(ValueError):
                        max(s)
                    with self.assertRaises(ValueError):
                        min(s)
                    self.assertEqual(max(s, default="d"), "d")
                    self.assertIsNone(min(s, default=None))
                    continue
                hi, lo = want[0], want[0]
                for c in want:
                    if c > hi:
                        hi = c
                    if c < lo:
                        lo = c
                self.assertEqual(max(s), hi)
                self.assertEqual(min(s), lo)
                self.assertEqual(max(s, default="d"), hi)
                self.assertEqual(max(s, key=lambda c: -ord(c)), lo)
                self.assertEqual(min(s, key=ord), lo)
                self.assertEqual(max(s, key=None), hi)
            self.assertEqual(max("ab", "aa"), "ab")
            self.assertEqual(min("b", "a", "c"), "a")
            self.assertEqual(max(["bb", "a"]), "bb")

    def test_iterators_step_by_character(self):
        for _ in range(HOT // 20):
            for s in TEXTS:
                want = chars_of(s)
                it = iter(s)
                got = []
                while True:
                    try:
                        got.append(next(it))
                    except StopIteration:
                        break
                self.assertEqual(got, want)
                self.assertEqual(list(it), [])
                self.assertEqual(list(map(ord, s)), [ord(c) for c in want])
                self.assertEqual(sum(map(ord, s)), sum(ord(c) for c in want))
                self.assertEqual(list(enumerate(s)), list(enumerate(want)))
                self.assertEqual(list(zip(s, s[1:])), list(zip(want, want[1:])))
                self.assertEqual(list(map(str.upper, s)), [c.upper() for c in want])
                self.assertEqual(list(filter(str.isalpha, s)), [c for c in want if c.isalpha()])
                self.assertEqual([c for c in s], want)
                it = iter(s)
                head = [c for _, c in zip(range(2), it)]
                self.assertEqual(head + list(it), want)
                it = iter(s)
                if want:
                    next(it)
                    self.assertEqual(it.__length_hint__(), len(want) - 1)
                    self.assertEqual(list(it), want[1:])

    def test_iterator_after_partial_steps(self):
        for _ in range(HOT // 10):
            it = iter("a\u00e9b\u20acc")
            self.assertEqual(next(it), "a")
            self.assertEqual(next(it), "\u00e9")
            self.assertEqual(list(map(ord, it)), [98, 0x20AC, 99])
            it = iter("hello")
            self.assertEqual(next(it), "h")
            self.assertEqual(tuple(it), ("e", "l", "l", "o"))
            self.assertEqual(max(iter("hello")), "o")
            self.assertEqual(set(iter("hello")), {"h", "e", "l", "o"})


def rfind_ref(hay, needle, start=0, end=None):
    n = len(hay)
    if end is None:
        end = n
    if start < 0:
        start = max(0, start + n)
    if end < 0:
        end = max(0, end + n)
    end = min(end, n)
    k = end - len(needle)
    while k >= start:
        if hay[k : k + len(needle)] == needle:
            return k
        k -= 1
    return -1


class ReverseSearchTest(unittest.TestCase):
    HAYS = [
        "",
        "a",
        "abcabcabc",
        "The quick brown fox jumps over the lazy dog " * 4,
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaab",
        "ab" * 200,
        "x" * 300 + "needle" + "y" * 300,
        "na\u00efve caf\u00e9 na\u00efve",
        "/usr/local/lib/python3/site.py",
        "\u4e2d\u6587\u4e2d\u6587\u4e2d",
    ]
    NEEDLES = ["", "a", "ab", "abc", "fox", "the ", "aab", "ba", "needle", "ne", "zz", "\u00efve", "\u00e9 n", "/", "py", "\u6587\u4e2d", "aaaaaaaaab", "b" * 9]

    def test_str_rfind_and_rindex(self):
        for _ in range(HOT // 200):
            for hay in self.HAYS:
                for needle in self.NEEDLES:
                    want = rfind_ref(hay, needle)
                    self.assertEqual(hay.rfind(needle), want, (hay[:20], needle))
                    if want < 0:
                        with self.assertRaises(ValueError):
                            hay.rindex(needle)
                    else:
                        self.assertEqual(hay.rindex(needle), want)
                    for start, end in ((1, None), (0, -1), (2, 9), (-7, None), (5, 3), (0, 10**9)):
                        self.assertEqual(
                            hay.rfind(needle, start, end),
                            rfind_ref(hay, needle, start, end),
                            (hay[:20], needle, start, end),
                        )
                    self.assertEqual(hay.rpartition(needle)[1] == needle if needle else True, want >= 0 or not needle)

    def test_bytes_rfind(self):
        for _ in range(HOT // 200):
            for hay in self.HAYS:
                for needle in self.NEEDLES:
                    h, n = hay.encode(), needle.encode()
                    want = rfind_ref(h, n)
                    self.assertEqual(h.rfind(n), want)
                    self.assertEqual(bytearray(h).rfind(n), want)
                    for start, end in ((1, None), (0, -1), (2, 9), (-7, None)):
                        self.assertEqual(h.rfind(n, start, end), rfind_ref(h, n, start, end))
                    if n:
                        self.assertEqual(h.rsplit(n, 1), [h[:want], h[want + len(n) :]] if want >= 0 else [h])

    def test_many_first_bytes_without_a_match(self):
        hay = "ab" * 500 + "ac" + "ab" * 500
        for _ in range(HOT // 20):
            self.assertEqual(hay.rfind("ac"), 1000)
            self.assertEqual(hay.rfind("ad"), -1)
            self.assertEqual(hay.rfind("abab"), len(hay) - 4)
            self.assertEqual(hay.rfind("acab"), 1000)
            self.assertEqual(hay.encode().rfind(b"ac"), 1000)
            self.assertEqual(("a" * 50 + "b").rfind("a" * 20 + "c"), -1)


class BytesLoopTest(unittest.TestCase):
    def test_bytes_loop_items(self):
        datas = [b"", b"a", b"hello world", bytes(range(256)), b"\x00\xff" * 9]

        def total(data):
            t = 0
            for b in data:
                t += b
            return t

        def kinds(data):
            out = []
            for b in data:
                out.append(type(b) is int and 0 <= b < 256)
            return all(out)

        for _ in range(HOT // 4):
            for data in datas:
                self.assertEqual(total(data), sum(data))
                self.assertTrue(kinds(data))
                self.assertEqual(total(bytearray(data)), sum(data))
                self.assertEqual(total(memoryview(data)), sum(data))

    def test_one_site_many_iterables(self):
        def walk(xs):
            out = []
            for x in xs:
                out.append(x)
            return out

        shapes = [b"abc", "abc", [1, 2], (3, 4), range(3), {5: 6}, bytearray(b"xy"), b"", ""]
        for _ in range(HOT // 4):
            for xs in shapes:
                self.assertEqual(walk(xs), list(xs))

    def test_loop_local_holds_last_reference(self):
        log = []

        class Loud:
            def __del__(self):
                log.append(1)

        def run(data):
            b = Loud()
            for b in data:
                pass
            return b

        for _ in range(HOT // 4):
            self.assertEqual(run(b"xyz"), ord("z"))
        self.assertEqual(len(log), HOT // 4)

    def test_break_and_resume(self):
        def head(data, stop):
            it = iter(data)
            got = []
            for b in it:
                if b == stop:
                    break
                got.append(b)
            return got, list(it)

        for _ in range(HOT // 4):
            self.assertEqual(head(b"abcdef", ord("d")), ([97, 98, 99], [101, 102]))
            self.assertEqual(head(b"abc", 0), ([97, 98, 99], []))

    def test_nested_and_enumerated(self):
        def pairs(data):
            n = 0
            for a in data:
                for b in data:
                    n += a ^ b
            return n

        for _ in range(HOT // 20):
            self.assertEqual(pairs(b"wxyz"), sum(a ^ b for a in b"wxyz" for b in b"wxyz"))
            self.assertEqual([i * b for i, b in enumerate(b"abc")], [0, 98, 198])


class AsciiTest(unittest.TestCase):
    def test_ascii_of_plain_values(self):
        class Named:
            def __repr__(self):
                return "caf\u00e9"

        for _ in range(HOT):
            self.assertEqual(ascii("hello world"), "'hello world'")
            self.assertEqual(ascii("it's"), '"it\'s"')
            self.assertEqual(ascii("caf\u00e9"), "'caf\\xe9'")
            self.assertEqual(ascii("\u20ac\U0001f600"), "'\\u20ac\\U0001f600'")
            self.assertEqual(ascii("a\nb\t"), "'a\\nb\\t'")
            self.assertEqual(ascii(""), "''")
            self.assertEqual(ascii(12), "12")
            self.assertEqual(ascii(-1.5), "-1.5")
            self.assertEqual(ascii(None), "None")
            self.assertEqual(ascii(True), "True")
            self.assertEqual(ascii(["\u00e9", 1]), "['\\xe9', 1]")
            self.assertEqual(ascii(Named()), "caf\\xe9")
            self.assertEqual(list(map(ascii, ["a", "\u00e9", 3])), ["'a'", "'\\xe9'", "3"])

    def test_one_argument_builtins_refuse_two(self):
        calls = [abs, ascii, bin, callable, chr, hash, hex, id, oct, ord, repr, len]
        for _ in range(HOT // 20):
            for f in calls:
                with self.assertRaises(TypeError):
                    f()
                with self.assertRaises(TypeError):
                    f(1, 2)
                with self.assertRaises(TypeError):
                    f(*(1, 2, 3))
            with self.assertRaises(TypeError):
                ascii(1, 2)
            with self.assertRaises(TypeError):
                ord("a", 1)
            with self.assertRaises(TypeError):
                float(1, 2)
            self.assertEqual(float(), 0.0)
            self.assertEqual(abs(-3), 3)
            self.assertEqual(ord("a"), 97)


class WideIntTextTest(unittest.TestCase):
    def test_str_of_ints_up_to_128_bits(self):
        def digits(n):
            if n == 0:
                return "0"
            sign = "-" if n < 0 else ""
            n = abs(n)
            out = []
            while n:
                n, r = divmod(n, 10)
                out.append("0123456789"[r])
            return sign + "".join(reversed(out))

        values = [2**63, 2**64 - 1, 2**64, 2**64 + 1, 2**96, 2**127 - 1, 2**127, 2**128 - 1, 2**128, 2**129 + 7]
        values += [k * 1000000000 + 5 for k in values]
        values += [1000000000000000000 * 1000000000000, 1000000000000000000 * 10 + 1, 3 * 2**100 + 12345678901234567890]
        values += [int("1" + "0" * k) for k in range(18, 42)]
        values += [int("9" * k) for k in range(18, 42)]
        for _ in range(HOT // 100):
            for v in values:
                for n in (v, -v, v + 1, v - 1):
                    self.assertEqual(str(n), digits(n))
                    self.assertEqual(repr(n), digits(n))
                    self.assertEqual(f"{n}", digits(n))
                    self.assertEqual("%d" % n, digits(n))
                    self.assertEqual(int(str(n)), n)


class FactorialTest(unittest.TestCase):
    def test_factorials(self):
        import math

        want = 1
        table = [1]
        for k in range(1, 130):
            want *= k
            table.append(want)
        for _ in range(HOT // 100):
            for k, v in enumerate(table):
                self.assertEqual(math.factorial(k), v)
                self.assertIs(type(math.factorial(k)), int)
            self.assertEqual(math.factorial(True), 1)
            self.assertEqual(math.factorial(False), 1)
        self.assertEqual(math.factorial(20), 2432902008176640000)
        self.assertEqual(math.factorial(21), 51090942171709440000)
        self.assertEqual(math.factorial(300) // math.factorial(298), 300 * 299)
        with self.assertRaises(ValueError):
            math.factorial(-1)
        with self.assertRaises(TypeError):
            math.factorial(2.0)
        with self.assertRaises(TypeError):
            math.factorial("3")


class TotalSecondsTest(unittest.TestCase):
    def test_total_seconds(self):
        import datetime

        td = datetime.timedelta

        def ref(d):
            return ((d.days * 86400 + d.seconds) * 10**6 + d.microseconds) / 10**6

        class Span(td):
            pass

        spans = [
            td(0),
            td(microseconds=1),
            td(microseconds=-1),
            td(days=3, seconds=20),
            td(days=-3, seconds=20, microseconds=7),
            td(seconds=0.1),
            td(days=365 * 285),
            td(days=104249, seconds=86399, microseconds=999999),
            td(days=104250),
            td(days=999999999, seconds=86399, microseconds=999999),
            td(days=-999999999),
            td(hours=1, minutes=1, seconds=1, milliseconds=1),
            Span(days=1, microseconds=5),
        ]
        for _ in range(HOT // 20):
            for d in spans:
                got = d.total_seconds()
                self.assertIs(type(got), float)
                self.assertEqual(got, ref(d))
                if abs(d.days) < 999999999:
                    self.assertEqual((-d).total_seconds(), ref(-d))
        self.assertEqual(td(days=1).total_seconds(), 86400.0)
        self.assertEqual(td(microseconds=-1).total_seconds(), -1e-06)
        with self.assertRaises(TypeError):
            td(1).total_seconds(1)
        self.assertEqual(td.total_seconds(td(seconds=2)), 2.0)
        with self.assertRaises((TypeError, AttributeError)):
            td.total_seconds(5)


if __name__ == "__main__":
    unittest.main()
