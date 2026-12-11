"""Text past ASCII: every index and a spread of slices of short and long
strings (accented Latin, CJK, astral characters, mixed runs) checked
against the list of their characters, in orders that move the lookup
forward, backward, from both ends and between two strings; stepped and
reversed slices of mixed widths; find, index, rfind and count with wide
needles and offsets; the case mappings and the character predicates;
replace and repr; set, hash, encode("latin-1") and ascii() of Latin-1
text; json.dumps of strings; loops, enumerate and map(ord, ...) over such
text; reversed() dict loops; and strings grown while indexed."""

import unittest

HOT = 2000

E = chr(0xE9)
CJK = chr(0x4E2D) + chr(0x6587)
FACE = chr(0x1F600)

TEXTS = [
    "na" + chr(0xEF) + "ve caf" + E + " cr" + chr(0xE8) + "me",
    CJK * 3 + " text " + CJK,
    "hi " + FACE + " there " + chr(0x1F680) + " ok",
    E,
    "a" + E,
    E + "a",
    FACE * 5,
    ("abc" + E) * 100,
    ("x" * 70 + CJK) * 12,
    (FACE + "ab" + E + CJK) * 150,
    "a" * 300 + E + "b" * 300,
    E + "a" * 700,
    "a" * 700 + E,
]


class IndexTest(unittest.TestCase):
    def test_every_index_forward_and_backward(self):
        for s in TEXTS:
            chars = list(s)
            n = len(chars)
            self.assertEqual(len(s), n)
            for i in range(n):
                self.assertEqual(s[i], chars[i])
            for i in range(n - 1, -1, -1):
                self.assertEqual(s[i], chars[i])
            for i in range(-1, -n - 1, -1):
                self.assertEqual(s[i], chars[i])
            with self.assertRaises(IndexError):
                s[n]
            with self.assertRaises(IndexError):
                s[-n - 1]

    def test_both_ends_in_turn(self):
        for s in TEXTS:
            chars = list(s)
            n = len(chars)
            for i in range(n):
                self.assertEqual(s[i], chars[i])
                self.assertEqual(s[n - 1 - i], chars[n - 1 - i])

    def test_scattered_indexes(self):
        for s in TEXTS:
            chars = list(s)
            n = len(chars)
            k = 1
            for _ in range(HOT):
                k = (k * 7919 + 13) % n
                self.assertEqual(s[k], chars[k])

    def test_two_strings_in_turn(self):
        a, b = TEXTS[7], TEXTS[9]
        la, lb = list(a), list(b)
        k = 1
        for _ in range(HOT):
            k = (k * 7919 + 13) % 400
            self.assertEqual(a[k], la[k])
            self.assertEqual(b[k * 2], lb[k * 2])
            self.assertEqual(a[-k - 1], la[-k - 1])

    def test_three_strings_in_turn(self):
        a, b, c = TEXTS[7], TEXTS[8], TEXTS[9]
        la, lb, lc = list(a), list(b), list(c)
        for k in range(350):
            self.assertEqual(a[k], la[k])
            self.assertEqual(b[-k - 1], lb[-k - 1])
            self.assertEqual(c[k * 2], lc[k * 2])

    def test_index_in_a_hot_function(self):
        def at(s, i):
            return s[i]

        def size(s):
            n = 0
            for _ in range(3):
                n += len(s)
            return n

        for s in TEXTS:
            chars = list(s)
            n = len(chars)
            for i in range(HOT):
                self.assertEqual(at(s, i % n), chars[i % n])
            self.assertEqual(size(s), 3 * n)


class SliceTest(unittest.TestCase):
    def test_slices(self):
        for s in TEXTS:
            chars = list(s)
            n = len(chars)
            bounds = [None, 0, 1, 2, 7, n // 2, n - 2, n - 1, n, n + 5, -1, -2, -7, -n, -n - 3]
            for a in bounds:
                for b in bounds:
                    self.assertEqual(s[a:b], "".join(chars[a:b]), (a, b))
                    self.assertEqual(len(s[a:b]), len(chars[a:b]))
            for step in (2, 3, -1, -2, 5, -7):
                for a in (None, 0, 3, -3, n):
                    for b in (None, 0, 5, -5, n):
                        self.assertEqual(s[a:b:step], "".join(chars[a:b:step]), (a, b, step))

    def test_long_steps_and_word_edges(self):
        for s in TEXTS:
            chars = list(s)
            n = len(chars)
            for step in (4, 5, 8, 9, 16, 17, 63, 64, 65):
                for a in (None, 0, 1, 7, 8, 9, n // 2):
                    self.assertEqual(s[a::step], "".join(chars[a::step]), (a, step))
                    self.assertEqual(s[a : n - 1 : step], "".join(chars[a : n - 1 : step]))
            for width in (1, 7, 8, 9, 15, 16, 17, 31, 32, 33):
                for a in range(0, max(1, n - width), max(1, n // 23)):
                    self.assertEqual(s[a : a + width], "".join(chars[a : a + width]), (a, width))
                    self.assertEqual(s[-a - width : n - a], "".join(chars[-a - width : n - a]))
        for pad in range(0, 20):
            for tail in range(0, 20):
                s = "a" * pad + E + "b" * tail + CJK[0] + "c" * pad + FACE
                chars = list(s)
                for i in range(len(chars)):
                    self.assertEqual(s[i], chars[i])
                    self.assertEqual(s[-i - 1], chars[-i - 1])
                self.assertEqual(s[::-1], "".join(chars[::-1]))
                self.assertEqual(s[pad : pad + tail + 2], "".join(chars[pad : pad + tail + 2]))

    def test_tail_and_reverse(self):
        for s in TEXTS:
            chars = list(s)
            for _ in range(HOT // 100):
                self.assertEqual(s[-20:], "".join(chars[-20:]))
                self.assertEqual(s[:-20], "".join(chars[:-20]))
                self.assertEqual(s[-20:-3], "".join(chars[-20:-3]))
                self.assertEqual(s[::-1], "".join(reversed(chars)))
                self.assertEqual(s[::-1][::-1], s)
                self.assertEqual(len(s[::-1]), len(chars))
                self.assertEqual(s[5:25], "".join(chars[5:25]))
            self.assertIs(type(s[1:]), str)
            self.assertEqual(s[:], s)
            self.assertEqual(s[0:0], "")
            self.assertEqual(s[-1:-5], "")

    def test_sliding_window(self):
        for s in TEXTS[7:10]:
            chars = list(s)
            n = len(chars)
            for pos in range(0, n - 5):
                self.assertEqual(s[pos : pos + 5], "".join(chars[pos : pos + 5]))
            for pos in range(n - 5, -1, -1):
                self.assertEqual(s[pos : pos + 5], "".join(chars[pos : pos + 5]))


class SearchTest(unittest.TestCase):
    def test_find_index_count_with_bounds(self):
        for s in TEXTS:
            chars = list(s)
            n = len(chars)
            needles = {chars[0], chars[-1], chars[n // 2], "".join(chars[n // 2 : n // 2 + 2]), "zz", ""}
            bounds = [None, 0, 1, n // 3, n // 2, n - 1, n, n + 3, -1, -n // 2, -n - 2]
            for sub in needles:
                want_all = [k for k in range(n + 1) if "".join(chars[k : k + len(sub)]) == sub]
                for a in bounds:
                    for b in bounds:
                        lo = 0 if a is None else (max(0, a + n) if a < 0 else a)
                        hi = n if b is None else (max(0, b + n) if b < 0 else min(b, n))
                        inside = [k for k in want_all if lo <= k and k + len(sub) <= hi]
                        args = (sub,) if a is None and b is None else (sub, a) if b is None else (sub, a, b)
                        if b is not None and a is None:
                            args = (sub, 0, b)
                        self.assertEqual(s.find(*args), inside[0] if inside else -1, (sub, a, b))
                        self.assertEqual(s.rfind(*args), inside[-1] if inside else -1, (sub, a, b))
                        if sub:
                            got = s.count(*args)
                            taken, last = 0, -1
                            for k in inside:
                                if k >= last:
                                    taken += 1
                                    last = k + len(sub)
                            self.assertEqual(got, taken, (sub, a, b))
                        if inside:
                            self.assertEqual(s.index(*args), inside[0])
                            self.assertEqual(s.rindex(*args), inside[-1])
                        else:
                            with self.assertRaises(ValueError):
                                s.index(*args)

    def test_search_in_a_loop(self):
        for s in TEXTS[7:10]:
            chars = list(s)
            sub = chars[3]
            want = [k for k, c in enumerate(chars) if c == sub]
            got = []
            at = s.find(sub)
            while at >= 0:
                got.append(at)
                at = s.find(sub, at + 1)
            self.assertEqual(got, want)
            got = []
            at = s.rfind(sub)
            while at >= 0:
                got.append(at)
                at = s.rfind(sub, 0, at)
            self.assertEqual(got, want[::-1])
            self.assertEqual(s.count(sub), len(want))
            self.assertEqual(s.split(sub), "".join(chars).split(sub))
            head, sep, tail = s.partition(sub)
            self.assertEqual(len(head), want[0])
            self.assertEqual(s.startswith(sub, want[1]), True)
            self.assertEqual(s.endswith(sub, 0, want[1] + 1), True)

    def test_slice_bounds_of_other_types(self):
        class Ix:
            def __init__(self, v):
                self.v = v

            def __index__(self):
                return self.v

        for s in TEXTS[:3] + ["plain ascii text"]:
            chars = list(s)
            self.assertEqual(s[True:], "".join(chars[1:]))
            self.assertEqual(s[: -True], "".join(chars[:-1]))
            self.assertEqual(s[Ix(1) : Ix(-1)], "".join(chars[1:-1]))
            self.assertEqual(s[Ix(-3) :], "".join(chars[-3:]))
            self.assertEqual(s[:: Ix(2)], "".join(chars[::2]))
            self.assertEqual(s[10**30 :], "")
            self.assertEqual(s[-(10**30) :], s)
            self.assertEqual(s[: 10**30], s)
            self.assertEqual(s[Ix(2)], chars[2])
            with self.assertRaises(TypeError):
                s["1":]
            with self.assertRaises(TypeError):
                s[1.0:]
            with self.assertRaises(ValueError):
                s[::0]


class CaseTest(unittest.TestCase):
    SIGMA, SMALL, FINAL = chr(0x3A3), chr(0x3C3), chr(0x3C2)

    def test_mostly_ascii_text(self):
        s = "na" + chr(0xEF) + "ve CAF" + chr(0xC9) + " cr" + chr(0xE8) + "me br" + chr(0xFB) + "l" + chr(0xE9) + "e"
        low = "na" + chr(0xEF) + "ve caf" + chr(0xE9) + " cr" + chr(0xE8) + "me br" + chr(0xFB) + "l" + chr(0xE9) + "e"
        for _ in range(HOT // 20):
            self.assertEqual(s.lower(), low)
            self.assertEqual(s.upper(), "NA" + chr(0xCF) + "VE CAF" + chr(0xC9) + " CR" + chr(0xC8) + "ME BR" + chr(0xDB) + "L" + chr(0xC9) + "E")
            self.assertEqual(s.title(), "Na" + chr(0xEF) + "ve Caf" + chr(0xE9) + " Cr" + chr(0xE8) + "me Br" + chr(0xFB) + "l" + chr(0xE9) + "e")
            self.assertEqual(s.capitalize(), "Na" + low[2:])
            self.assertEqual(s.swapcase(), "NA" + chr(0xCF) + "VE caf" + chr(0xE9) + " CR" + chr(0xC8) + "ME BR" + chr(0xDB) + "L" + chr(0xC9) + "E")
            self.assertEqual(s.swapcase().swapcase(), s)

    def test_first_character_past_ascii(self):
        s = chr(0xE9) + "COLE d'" + chr(0xE9) + "t" + chr(0xC9) + " x1y z"
        self.assertEqual(s.capitalize(), chr(0xC9) + "cole d'" + chr(0xE9) + "t" + chr(0xE9) + " x1y z")
        self.assertEqual(s.title(), chr(0xC9) + "cole D'" + chr(0xC9) + "t" + chr(0xE9) + " X1Y Z")
        self.assertEqual(("1a" + chr(0xE9) + "b").title(), "1A" + chr(0xE9) + "b")
        self.assertEqual((chr(0xDF) + "a").capitalize(), "Ssa")
        self.assertEqual((chr(0xDF) + "a").title(), "Ssa")
        self.assertEqual(("a" + chr(0xDF)).upper(), "ASS")
        self.assertEqual(("x" + chr(0xDF)).swapcase(), "XSS")
        self.assertEqual((chr(0x1C6) + "x").title(), chr(0x1C5) + "x")
        self.assertEqual((chr(0x130) + "A").lower(), "i" + chr(0x307) + "a")

    def test_sigma(self):
        S, sm, fin = self.SIGMA, self.SMALL, self.FINAL
        A, al = chr(0x391), chr(0x3B1)
        self.assertEqual(S.lower(), sm)
        self.assertEqual((A + S).lower(), al + fin)
        self.assertEqual((A + S + A).lower(), al + sm + al)
        self.assertEqual((A + S + " " + S + A).lower(), al + fin + " " + sm + al)
        self.assertEqual(("a" + S + ".").lower(), "a" + fin + ".")
        self.assertEqual(("a" + S + "'b").lower(), "a" + sm + "'b")
        self.assertEqual(("A" + S + " x").title(), "A" + fin + " X")
        self.assertEqual(("A" + S + "b").title(), "A" + sm + "b")
        self.assertEqual(("a" + S).capitalize(), "A" + fin)
        self.assertEqual((S + "a" + S).capitalize(), S + "a" + fin)
        self.assertEqual(("a" + S).swapcase(), "A" + fin)
        self.assertEqual(("ab" + S + "c " + S).swapcase(), "AB" + sm + "C " + sm)
        self.assertEqual((A + S).casefold(), al + sm)

    def test_other_scripts(self):
        cyr = chr(0x41F) + chr(0x440) + chr(0x438) + " " + chr(0x43C) + chr(0x438) + chr(0x440)
        self.assertEqual(cyr.upper().lower(), cyr.lower())
        self.assertEqual(cyr.title(), chr(0x41F) + chr(0x440) + chr(0x438) + " " + chr(0x41C) + chr(0x438) + chr(0x440))
        self.assertEqual(cyr.swapcase(), chr(0x43F) + chr(0x420) + chr(0x418) + " " + chr(0x41C) + chr(0x418) + chr(0x420))
        cjk = CJK + "abc" + CJK
        self.assertEqual(cjk.title(), CJK + "Abc" + CJK)
        self.assertEqual(cjk.capitalize(), cjk)
        self.assertEqual(cjk.swapcase(), CJK + "ABC" + CJK)
        self.assertEqual(cjk.upper().lower(), cjk)


class PredicateTest(unittest.TestCase):
    def test_predicates_in_hot_functions(self):
        def alpha(s):
            return s.isalpha()

        def digit(s):
            return s.isdigit()

        def space(s):
            return s.isspace()

        cases = [
            # text, isalpha, isdigit, isspace
            (E + "t" + E, True, False, False),
            ("caf" + E, True, False, False),
            ("caf" + E + " ", False, False, False),
            ("caf" + E + "1", False, False, False),
            (CJK, True, False, False),
            (FACE, False, False, False),
            ("abc", True, False, False),
            ("", False, False, False),
            ("12" + chr(0x663), False, True, False),
            (chr(0x663) + "12", False, True, False),
            ("1" + chr(0xB2), False, True, False),
            ("1" + chr(0xBD), False, False, False),
            (" " + chr(0xA0) + chr(0x2003), False, False, True),
            (chr(0x3000) + "\t", False, False, True),
            (" " + chr(0x200B), False, False, False),
            ("a" + chr(0x301), False, False, False),
            (chr(0x2160), False, False, False),
            (chr(0xAA) + chr(0x1C5), True, False, False),
        ]
        for _ in range(HOT // 10):
            for text, a, d, sp in cases:
                self.assertIs(alpha(text), a, ascii(text))
                self.assertIs(digit(text), d, ascii(text))
                self.assertIs(space(text), sp, ascii(text))

    def test_count_and_find_of_wide_needles(self):
        def count(s, sub):
            return s.count(sub)

        def find(s, sub):
            return s.find(sub)

        s = ("abc" + E + chr(0xE8) + CJK + FACE + chr(0x1F680)) * 30
        chars = list(s)
        for sub in (E, chr(0xE8), E + chr(0xE8), CJK, CJK[1], FACE, chr(0x1F680), chr(0x1F601), chr(0xE8) + CJK[0], chr(0xEA), "c" + E, CJK[1] + FACE + chr(0x1F680) + "abc" + E):
            want = sum(1 for k in range(len(chars)) if "".join(chars[k : k + len(sub)]) == sub)
            first = next((k for k in range(len(chars)) if "".join(chars[k : k + len(sub)]) == sub), -1)
            for _ in range(HOT // 100):
                self.assertEqual(count(s, sub), want, ascii(sub))
                self.assertEqual(find(s, sub), first, ascii(sub))
        self.assertEqual((E * 9).count(E * 2), 4)
        self.assertEqual((E * 9).find(E * 2, 1), 1)
        self.assertEqual((CJK[0] * 5 + CJK[1]).find(CJK[0] + CJK[1]), 4)
        self.assertEqual((chr(0xE9) * 40 + chr(0xE8)).find(chr(0xE9) + chr(0xE8)), 39)
        self.assertEqual((chr(0xE9) * 40).find(chr(0xE9) + chr(0xE8)), -1)
        self.assertEqual((chr(0x4E2D) * 40).count(chr(0x4E2D) + chr(0x4E2E)), 0)


class ReplaceAndReprTest(unittest.TestCase):
    def test_replace_of_wide_needles(self):
        def swap(s, a, b):
            return s.replace(a, b)

        s = ("abc" + E + chr(0xE8) + CJK + FACE + "x") * 40
        chars = list(s)
        cases = [(E, "e"), (E, ""), (E, CJK), (chr(0xE8) + CJK[0], "-"), (CJK, "zh"), (FACE, ":)"), (FACE + "x", ""), (chr(0xEA), "!"), (E + chr(0xE8), E), (CJK[1] + FACE + "xabc" + E, "#")]
        for old, new in cases:
            want = new.join(s.split(old))
            for _ in range(HOT // 100):
                self.assertEqual(swap(s, old, new), want, ascii(old))
            self.assertEqual(s.replace(old, new, 0), s)
            self.assertEqual(s.replace(old, new, 1), new.join(s.split(old, 1)))
            self.assertEqual(s.replace(old, new, 3), new.join(s.split(old, 3)))
            self.assertEqual(len(s.replace(old, new)), len(s) + s.count(old) * (len(new) - len(old)))
        self.assertIs(s.replace(chr(0xEA), "!"), s)
        self.assertEqual((E * 7).replace(E * 2, "x"), "xxx" + E)
        self.assertEqual((E * 7).replace(E * 2, "x", 2), "xx" + E * 3)
        self.assertEqual((chr(0xE9) * 3 + chr(0xE8)).replace(chr(0xE9) + chr(0xE8), "!"), chr(0xE9) * 2 + "!")
        self.assertEqual((CJK[0] * 3).replace(CJK[0] + CJK[1], "!"), CJK[0] * 3)
        long_needle = (E + "abcdefgh") * 3
        self.assertEqual(("x" + long_needle + "y" + long_needle).replace(long_needle, "-"), "x-y-")

    def test_repr_of_text_past_ascii(self):
        def r(s):
            return repr(s)

        cases = [
            ("caf" + E, "'caf" + E + "'"),
            (E, "'" + E + "'"),
            ("it's " + E, '"it\'s ' + E + '"'),
            ("a'b\"" + E, "'a\\'b\"" + E + "'"),
            (E + "\n" + E, "'" + E + "\\n" + E + "'"),
            ("\t" + CJK + "\\", "'\\t" + CJK + "\\\\'"),
            (chr(0x85) + "a", "'\\x85a'"),
            ("a" + chr(0xA0) + "b", "'a\\xa0b'"),
            (chr(0x200B) + "z", "'\\u200bz'"),
            (chr(0xAD), "'\\xad'"),
            (FACE, "'" + FACE + "'"),
            (chr(0xE0001) + "q", "'\\U000e0001q'"),
            ("\x00" + E + "\x7f", "'\\x00" + E + "\\x7f'"),
            ("plain", "'plain'"),
            ("", "''"),
        ]
        for _ in range(HOT // 100):
            for text, want in cases:
                self.assertEqual(r(text), want)
        for text, _ in cases:
            self.assertEqual(eval(repr(text)), text)
            self.assertEqual(repr([text]), "[" + repr(text) + "]")
            self.assertEqual("%r" % (text,), repr(text))
            self.assertEqual(f"{text!r}", repr(text))


class Latin1Test(unittest.TestCase):
    LATIN = "na" + chr(0xEF) + "ve caf" + E + " cr" + chr(0xE8) + "me " + chr(0xFF) + chr(0x80) + chr(0xA0) + chr(0xC0)

    def test_set_of_text(self):
        for s in (self.LATIN, E, E * 5, chr(0xFF) + "a" + chr(0xFF), chr(0x100) + E, CJK + E, FACE + "a", "a" * 130 + E, ""):
            for _ in range(HOT // 100):
                got = set(s)
                self.assertEqual(got, set(list(s)))
                self.assertEqual(len(got), len(dict.fromkeys(s)))
                self.assertEqual(sorted(got), sorted(dict.fromkeys(s)))
            self.assertEqual(frozenset(s), frozenset(list(s)))
            for c in s:
                self.assertIn(c, set(s))
        d = {c: i for i, c in enumerate(self.LATIN)}
        self.assertEqual(set(self.LATIN), set(d))

    def test_hash_of_text(self):
        s = self.LATIN
        for _ in range(HOT // 100):
            t = "".join(list(s))
            self.assertEqual(hash(s), hash(t))
            self.assertEqual(hash(s + "x"), hash("".join([s, "x"])))
        table = {s: 1, s + E: 2, E: 3, chr(0x100) + E: 4, CJK: 5, FACE: 6}
        for k, v in list(table.items()):
            self.assertEqual(table["".join(list(k))], v)
        self.assertNotEqual(hash(E), hash(chr(0x100)))
        self.assertEqual(hash(chr(0xE9)), hash("\u00e9"))

    def test_latin1_encode(self):
        s = self.LATIN
        for _ in range(HOT // 100):
            self.assertEqual(s.encode("latin-1"), bytes(ord(c) for c in s))
            self.assertEqual(s.encode("latin-1").decode("latin-1"), s)
            self.assertEqual(s.encode("iso-8859-1"), bytes(ord(c) for c in s))
        self.assertEqual(bytes(range(256)).decode("latin-1").encode("latin-1"), bytes(range(256)))
        for bad in (chr(0x100), "a" + CJK, E + FACE):
            with self.assertRaises(UnicodeEncodeError):
                bad.encode("latin-1")
        self.assertEqual((E + chr(0x100)).encode("latin-1", "replace"), E.encode("latin-1") + b"?")
        self.assertEqual("".encode("latin-1"), b"")

    def test_ascii_builtin(self):
        cases = [
            (self.LATIN, "'na\\xefve caf\\xe9 cr\\xe8me \\xff\\x80\\xa0\\xc0'"),
            (CJK, "'\\u4e2d\\u6587'"),
            (FACE, "'\\U0001f600'"),
            ("it's", '"it\'s"'),
            ("a\nb", "'a\\nb'"),
            ("", "''"),
        ]
        for _ in range(HOT // 100):
            for text, want in cases:
                self.assertEqual(ascii(text), want)
        self.assertEqual(ascii([E, CJK]), "['\\xe9', '\\u4e2d\\u6587']")
        for text, _ in cases:
            self.assertEqual(eval(ascii(text)), text)

    def test_repr_mixed_quotes_and_signs(self):
        for text in ("'" + E, '"' + E, "'\"" + E, E + chr(0xD7) + chr(0xF7), "\\" + E + "\\", chr(0x7F) + E, "a\x1b" + E):
            self.assertEqual(eval(repr(text)), text)
        self.assertEqual(repr("'" + E), '"\'' + E + '"')
        self.assertEqual(repr("'\"" + E), "'\\'\"" + E + "'")
        self.assertEqual(repr(chr(0xD7) + chr(0xF7)), "'" + chr(0xD7) + chr(0xF7) + "'")
        self.assertEqual(repr(chr(0x7F) + E), "'\\x7f" + E + "'")


class JsonStringTest(unittest.TestCase):
    def test_dumps_of_strings(self):
        import json

        cases = [
            "plain text",
            "caf" + E + " cr" + chr(0xE8) + "me",
            CJK + " and " + FACE,
            'q"uo\\te\n\t\r\x08\x0c\x01\x1f' + chr(0x7F) + E,
            "",
            chr(0x7F),
            chr(0xFFFF) + chr(0x10000) + chr(0x10FFFF),
            "a" * 100 + E + "b" * 100,
        ]
        for _ in range(HOT // 100):
            for text in cases:
                out = json.dumps(text)
                self.assertTrue(out.isascii())
                self.assertEqual(json.loads(out), text)
                raw = json.dumps(text, ensure_ascii=False)
                self.assertEqual(json.loads(raw), text)
        self.assertEqual(json.dumps(E), '"\\u00e9"')
        self.assertEqual(json.dumps(FACE), '"\\ud83d\\ude00"')
        self.assertEqual(json.dumps(chr(0x7F)), '"\\u007f"')
        self.assertEqual(json.dumps(chr(0x7F), ensure_ascii=False), '"' + chr(0x7F) + '"')
        self.assertEqual(json.dumps('a"b\\c\x01'), '"a\\"b\\\\c\\u0001"')
        self.assertEqual(json.dumps(E + "\n", ensure_ascii=False), '"' + E + '\\n"')
        self.assertEqual(json.dumps([E, {"k" + E: CJK}]), '["\\u00e9", {"k\\u00e9": "\\u4e2d\\u6587"}]')

        class S(str):
            pass

        self.assertEqual(json.dumps(S("x" + E)), '"x\\u00e9"')
        from json.encoder import encode_basestring, encode_basestring_ascii

        self.assertEqual(encode_basestring_ascii("a" + E), '"a\\u00e9"')
        self.assertEqual(encode_basestring("a" + E + '"'), '"a' + E + '\\""')
        with self.assertRaises(TypeError):
            encode_basestring_ascii(5)


class LatinLoopTest(unittest.TestCase):
    def test_loops_over_latin1_text(self):
        def chars(s):
            out = []
            for c in s:
                out.append(c)
            return out

        def count(s, want):
            n = 0
            for c in s:
                if c == want:
                    n += 1
            return n

        def ords(s):
            t = 0
            for c in s:
                t += ord(c)
            return t

        texts = [
            "na" + chr(0xEF) + "ve caf" + E + " cr" + chr(0xE8) + "me " + chr(0xFF) + chr(0x80) + chr(0xBF) + chr(0xC0),
            E * 20,
            "abc" + CJK + E + FACE + chr(0xFF),
            chr(0x100) + chr(0xFF) + chr(0x7FF) + chr(0x800),
            "",
            "plain ascii",
        ]
        for _ in range(HOT // 10):
            for s in texts:
                self.assertEqual(chars(s), list(s))
                self.assertEqual(count(s, E), s.count(E))
                self.assertEqual(ords(s), sum(map(ord, s)))
        for s in texts:
            got = chars(s)
            for a, b in zip(got, s):
                self.assertEqual(a, b)
                if ord(a) < 256:
                    self.assertIs(a, chr(ord(a)))
        it = iter(texts[0])
        self.assertEqual(next(it), "n")
        self.assertEqual(chars(it), list(texts[0][1:]))


class MixedWidthReverseTest(unittest.TestCase):
    def test_reverse_mixed_widths(self):
        alpha = ["a", " ", E, chr(0xFF), chr(0x100), chr(0x7FF), chr(0x800), CJK[0], chr(0xFFFF), FACE, chr(0x10FFFF)]
        state = 12345
        for _ in range(3000):
            state = (state * 1103515245 + 12345) % 2147483648
            n = state % 41
            chars = []
            for _ in range(n):
                state = (state * 1103515245 + 12345) % 2147483648
                chars.append(alpha[(state >> 8) % len(alpha)])
            s = "".join(chars)
            got = s[::-1]
            self.assertEqual(list(got), chars[::-1])
            self.assertEqual(len(got), n)
            self.assertEqual(got[::-1], s)


class ReversedAndUpdateTest(unittest.TestCase):
    def test_reversed_dict_loops(self):
        def keys(d):
            out = []
            for k in reversed(d):
                out.append(k)
            return out

        def values(d):
            out = []
            for v in reversed(d.values()):
                out.append(v)
            return out

        def total(d):
            t = 0
            for k in reversed(d):
                t += d[k]
            return t

        d = {"k%d" % i: i for i in range(20)}
        for _ in range(HOT // 10):
            self.assertEqual(keys(d), list(d)[::-1])
            self.assertEqual(values(d), list(range(19, -1, -1)))
            self.assertEqual(total(d), 190)
            self.assertEqual(keys({}), [])
            self.assertEqual(keys({1: 2}), [1])
        e = dict(d)
        del e["k3"]
        e["z"] = 99
        self.assertEqual(keys(e), list(e)[::-1])
        self.assertEqual(values(e), list(e.values())[::-1])

    def test_reversed_dict_changed_in_the_loop(self):
        def grow(d):
            for k in reversed(d):
                d[k + "x"] = 1

        for _ in range(HOT // 20):
            with self.assertRaises(RuntimeError):
                grow({"a": 1, "b": 2})
        it = reversed({"a": 1, "b": 2})
        self.assertEqual(next(it), "b")
        self.assertEqual(next(it), "a")
        self.assertRaises(StopIteration, next, it)
        self.assertRaises(StopIteration, next, it)

    def test_list_of_reversed(self):
        class Tracked:
            live = 0

            def __init__(self):
                Tracked.live += 1

            def __del__(self):
                Tracked.live -= 1

        tup = tuple(range(10))
        for _ in range(HOT // 10):
            self.assertEqual(list(reversed(tup)), [9, 8, 7, 6, 5, 4, 3, 2, 1, 0])
            self.assertEqual(tuple(reversed(tup)), tup[::-1])
            self.assertEqual(list(reversed(())), [])
            it = reversed(tup)
            next(it)
            self.assertEqual(list(it), [8, 7, 6, 5, 4, 3, 2, 1, 0])
            self.assertEqual(list(it), [])
        objs = tuple(Tracked() for _ in range(5))
        out = list(reversed(objs))
        self.assertEqual([o is p for o, p in zip(out, objs[::-1])], [True] * 5)
        del out, objs
        self.assertEqual(Tracked.live, 0)
        lst = [1, 2, 3]
        it = reversed(lst)
        self.assertEqual(list(it), [3, 2, 1])
        self.assertEqual(lst, [1, 2, 3])
        it = reversed(lst)
        lst.append(4)
        self.assertEqual(list(it), [3, 2, 1])
        self.assertEqual(sorted(reversed(tup)), list(tup))
        self.assertEqual(sum(reversed(tup)), 45)

    def test_update_of_an_empty_set(self):
        def fill(xs):
            s = set()
            s.update(xs)
            return s

        tup = tuple(range(10))
        for _ in range(HOT // 10):
            self.assertEqual(fill(tup), set(tup))
            self.assertEqual(fill([1, 1, 1, 2]), {1, 2})
            self.assertEqual(fill(()), set())
            self.assertEqual(fill([]), set())
            self.assertEqual(len(fill(range(300))), 300)
            self.assertEqual(fill(["a", "b", "a"]), {"a", "b"})
        big = fill([7] * 5000)
        self.assertEqual(big, {7})
        s = set()
        s.update(tup, [20, 21], {30}, frozenset({40}))
        self.assertEqual(s, set(tup) | {20, 21, 30, 40})


class GrowTest(unittest.TestCase):
    def test_string_grown_while_indexed(self):
        s = E
        want = [E]
        for i in range(600):
            piece = chr(0x100 + i % 50) + "ab"
            s += piece
            want.extend(piece)
            k = (i * 31) % len(want)
            self.assertEqual(s[k], want[k])
            self.assertEqual(s[-1], "b")
            self.assertEqual(len(s), len(want))
        self.assertEqual(list(s), want)

    def test_find_and_index_agree(self):
        for s in TEXTS:
            chars = list(s)
            for k in range(0, len(chars), max(1, len(chars) // 40)):
                c = chars[k]
                at = s.find(c)
                self.assertEqual(at, chars.index(c))
                self.assertEqual(s[at], c)
                at = s.rfind(c)
                self.assertEqual(s[at], c)
                self.assertEqual(at, len(chars) - 1 - chars[::-1].index(c))


if __name__ == "__main__":
    unittest.main()
