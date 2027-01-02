"""Loops over the characters of strings by index, which compiled code reads
as numbers: comparisons, ord(), and every use that needs the string."""

import sys
import unittest

ROUNDS = 40


def lcs(a, b):
    n, m = len(a), len(b)
    prev = [0] * (m + 1)
    for i in range(n):
        cur = [0] * (m + 1)
        for j in range(m):
            if a[i] == b[j]:
                cur[j + 1] = prev[j] + 1
            elif prev[j + 1] > cur[j]:
                cur[j + 1] = prev[j + 1]
            else:
                cur[j + 1] = cur[j]
        prev = cur
    return prev[m]


def palindrome(s):
    i, j = 0, len(s) - 1
    while i < j:
        if s[i] != s[j]:
            return False
        i += 1
        j -= 1
    return True


def count_vowels(s):
    n = 0
    for i in range(len(s)):
        c = s[i]
        if c == "a" or c == "e" or "i" == c or c == "o" or c == "u":
            n += 1
    return n


def classify(s):
    lower = upper = digits = other = 0
    i = 0
    while i < len(s):
        c = s[i]
        if "a" <= c <= "z":
            lower += 1
        elif "A" <= c <= "Z":
            upper += 1
        elif "0" <= s[i] <= "9":
            digits += 1
        else:
            other += 1
        i += 1
    return lower, upper, digits, other


def digits_value(s):
    total = 0
    for i in range(len(s)):
        total = total * 10 + ord(s[i]) - ord("0")
    return total


def runs(s):
    """`prev` starts as an empty string: it holds strings throughout."""
    prev = ""
    n = 0
    for i in range(len(s)):
        c = s[i]
        if c != prev:
            n += 1
        prev = c
    return n


def runs_none(s):
    prev = None
    n = 0
    for i in range(len(s)):
        if s[i] != prev:
            n += 1
        prev = s[i]
    return n


def tail(s):
    c = "none"
    for i in range(len(s)):
        c = s[i]
    return c


def last_char(s):
    for i in range(len(s)):
        c = s[i]
    return c


def tally(s):
    counts = {}
    for i in range(len(s)):
        c = s[i]
        if c in counts:
            counts[c] += 1
        else:
            counts[c] = 1
    return counts


def collect(s):
    out = []
    joined = ""
    for i in range(len(s)):
        c = s[i]
        if c != "-":
            out.append(c)
        joined = joined + c
    return out, joined


def member(s, table):
    n = 0
    for i in range(len(s)):
        if s[i] in table:
            n += 1
    return n


def ternary(s):
    n = 0
    for i in range(len(s)):
        c = s[i] if i % 2 else "x"
        if c == "x":
            n += 1
    return n


def backwards(s):
    out = 0
    for i in range(1, len(s) + 1):
        if s[-i] == s[i - 1]:
            out += i
    return out


def beyond(s, n):
    k = 0
    for i in range(n):
        if s[i] == "b":
            k += 1
    return k


def longer_constants(s):
    n = 0
    for i in range(len(s)):
        if s[i] == "ab":
            n += 100
        if s[i] == "":
            n += 100
        if s[i] > "":
            n += 1
        if s[i] < "ab":
            n += 1
    return n


def methods(s):
    n = 0
    for i in range(len(s)):
        c = s[i]
        if c.isdigit():
            n += int(c)
        elif c.upper() == c:
            n += 10
        n += len(c)
        if c[0] == c[-1]:
            n += 1
    return n


def swap(s, t):
    n = 0
    a, b = s[0], t[0]
    for i in range(min(len(s), len(t))):
        a, b = b, a
        if a > b:
            n += 1
        a = s[i]
        b = t[i]
    return n, a, b


def passes(s, f):
    n = 0
    for i in range(len(s)):
        n += f(s[i])
    return n


def rebound(s, t):
    n = 0
    for i in range(20):
        if s[i % len(s)] == "a":
            n += 1
        if i == 9:
            s = t
    return n


def each_vowel(s):
    n = 0
    for c in s:
        if c in "aeiou":
            n += 1
        if c not in ("a", "xyz", 3, "o"):
            n += 100
    return n


def each_test(s):
    """What every test of one character says, a digit each."""
    seen = set()
    for c in s:
        n = 0
        n = n * 2 + c.isdigit()
        n = n * 2 + c.isnumeric()
        n = n * 2 + c.isdecimal()
        n = n * 2 + c.isalpha()
        n = n * 2 + c.isalnum()
        n = n * 2 + c.isspace()
        n = n * 2 + c.isupper()
        n = n * 2 + c.islower()
        n = n * 2 + c.istitle()
        n = n * 2 + c.isascii()
        n = n * 2 + c.isidentifier()
        n = n * 2 + c.isprintable()
        seen.add((c, n))
    return seen


def one_test(c):
    n = 0
    for name in (
        "isdigit isnumeric isdecimal isalpha isalnum isspace isupper "
        "islower istitle isascii isidentifier isprintable"
    ).split():
        n = n * 2 + getattr(c, name)()
    return c, n


def each_run(s):
    out = []
    prev = ""
    k = 0
    for c in s:
        if c == prev:
            k += 1
        else:
            if k:
                out.append((prev, k))
            prev = c
            k = 1
    out.append((prev, k))
    return out


def each_reused(s):
    """The loop's variable is given other strings too."""
    out = []
    for c in s:
        if c == "a":
            c = "first"
        out.append(c)
    return out


def each_pair(s, t):
    n = 0
    for i, c in enumerate(s):
        if c == "b":
            n += i
    for x, y in zip(s, t):
        if x != y:
            n += 1000
    return n


def each_nested(s, t):
    n = 0
    for c in s:
        for d in t:
            if c == d:
                n += 1
            elif d == "!":
                break
        else:
            n += 100
    return n


def each_cased(s):
    n = 0
    out = []
    for c in s:
        if c.upper() == c:
            n += 1
        if c.lower() == "k":
            n += 100
        out.append(c.upper())
        out.append(c.lower())
    return n, "".join(out)


def each_until(s, stop):
    at = 0
    for c in s:
        if c == stop:
            raise ValueError(at, c)
        at += 1
    return at


def each_stepping(s):
    """Something only the interpreter does, now and then."""
    out = []
    n = 0
    for c in s:
        n += 1
        if n % 16 == 0:
            exec("out.append(c)", {"out": out, "c": c})
    return "".join(out)


def each_yielded(s):
    for c in s:
        if c != " ":
            yield c


def in_field(box):
    n = 0
    for c in box.text:
        if c == "a":
            n += 1
    for i in range(len(box.text)):
        if box.text[i] == "b":
            n += 10
    return n


class Box:
    def __init__(self, text):
        self.text = text


class Text(str):
    def __getitem__(self, i):
        return "a"


class CharLoops(unittest.TestCase):
    def again(self, want, f, *args):
        for _ in range(ROUNDS):
            self.assertEqual(f(*args), want)

    def test_lcs(self):
        a = "the quick brown fox" * 3
        b = "that quirky crown fix" * 3
        first = lcs(a, b)
        self.assertEqual(first, 45)
        self.again(first, lcs, a, b)
        self.again(3, lcs, "\u00e9t\u00e9", "\u00e9t\u00e9s")
        self.again(first, lcs, a, b)

    def test_palindrome(self):
        for s, want in [
            ("", True),
            ("a", True),
            ("abcba" * 9, True),
            ("abcbad" * 9, False),
            ("\u0394x\U0001f600x\u0394", True),
            ("\u0394x\U0001f600y\u0394", False),
        ]:
            self.again(want, palindrome, s)

    def test_vowels(self):
        self.again(120, count_vowels, "education is" * 20)
        self.again(3, count_vowels, "\u00e9ducat\u00efon")

    def test_classify(self):
        self.again((60, 40, 60, 80), classify, "abCD?!123 z@" * 20)
        self.again((1, 1, 0, 2), classify, "a\u00e9Z\u4e2d")

    def test_ord(self):
        self.again(9876543210, digits_value, "9876543210")
        self.again(98765, digits_value, "98765")

    def test_runs(self):
        for f in (runs, runs_none):
            self.again(80, f, "aabbbc\u0101\u0101" * 20)
            self.again(60, f, "aabbbc" * 20)
            self.again(0, f, "")

    def test_values_after(self):
        self.again("z", tail, "abc" * 9 + "z")
        self.again("none", tail, "")
        self.again("\u00ff", last_char, "abc\u00ff")
        self.again("c", last_char, "abc" * 30)
        with self.assertRaises(UnboundLocalError):
            last_char("")

    def test_tally(self):
        self.again({"a": 20, "b": 40, "\u0101": 20}, tally, "ab\u0101b" * 20)
        self.again({"a": 20, "b": 40}, tally, "abb" * 20)

    def test_collect(self):
        s = "a-b" * 20
        self.again((["a", "b"] * 20, s), collect, s)
        out, joined = collect("\u00e9-\u4e2d")
        self.assertEqual((out, joined), (["\u00e9", "\u4e2d"], "\u00e9-\u4e2d"))

    def test_member(self):
        self.again(40, member, "abc" * 20, "xcb")
        self.again(40, member, "abc" * 20, {"a", "b"})
        self.again(40, member, "abc" * 20, ["a", "b"])

    def test_ternary(self):
        self.again(50, ternary, "axbyxx" * 10)

    def test_backwards(self):
        self.again(1830, backwards, "a" * 60)
        self.again(465, backwards, "a" * 30)

    def test_beyond(self):
        self.again(20, beyond, "abc" * 20, 60)
        for _ in range(3):
            with self.assertRaises(IndexError) as caught:
                beyond("abc" * 20, 61)
        self.assertEqual(str(caught.exception), "string index out of range")

    def test_longer_constants(self):
        # ("a" < "ab", "b" isn't.)
        self.again(90, longer_constants, "ab" * 30)

    def test_methods(self):
        self.again(20 * (3 + 10 + 8), methods, "a3Bz" * 20)

    def test_swap(self):
        self.again((30, "a", "b"), swap, "a" * 30, "b" * 30)

    def test_passes(self):
        self.again(97 * 30, passes, "a" * 30, ord)
        self.again(30, passes, "a" * 30, lambda c: c == "a")
        self.again(30, passes, "a" * 30, len)

    def test_rebound(self):
        self.again(10, rebound, "a", "b")
        self.again(20, rebound, "a", "a")
        self.again(14, rebound, "a", "\u00e9ab")
        self.again(20, rebound, "a", Text("b"))
        self.again(10, rebound, "a", ["b"])

    def test_each_vowel(self):
        want = 20 * 5 + 20 * 8 * 100
        self.again(want, each_vowel, "beautiful" * 20)
        self.again(300, each_vowel, "\u00e9\u4e2d\u0101")
        self.again(0, each_vowel, "")

    def test_each_test(self):
        text = "".join(map(chr, range(256))) + "\u0660\u00b2\u4e2d\u01c5\u2003\u0391"
        want = {one_test(c) for c in text}
        self.again(want, each_test, text)
        want = {one_test(c) for c in map(chr, range(128))}
        self.again(want, each_test, "".join(map(chr, range(128))))

    def test_each_run(self):
        self.again([("a", 3), ("b", 1)] * 20, each_run, "aaab" * 20)
        self.again([("\u00e9", 2), ("b", 1)], each_run, "\u00e9\u00e9b")
        self.again([("", 0)], each_run, "")

    def test_each_reused(self):
        self.again(["first", "b", "\u00e9"] * 20, each_reused, "ab\u00e9" * 20)

    def test_each_pair(self):
        s = "abc" * 20
        self.again(sum(range(1, 60, 3)), each_pair, s, s)
        self.again(1 + 2000, each_pair, "ab", "cd" * 9)
        self.again(1 + 1000, each_pair, "ab\u00e9", "ab\u00e8")

    def test_each_nested(self):
        self.again(30 * (3 + 100), each_nested, "a" * 30, "abaca")
        self.again(30 * 2, each_nested, "a" * 30, "aba!aa")
        self.again(3, each_nested, "\u00e9" * 3, "\u00e9!")

    def test_each_cased(self):
        # (The Kelvin sign's lower case is an ASCII k; a sharp s and a
        # ligature have upper cases of several characters.)
        ascii_text = "".join(map(chr, range(128)))
        wide = "\u212a\u00e9\u00c9\u00df\ufb01\u0130k\u4e2d"
        for text in [ascii_text, wide, "aK" * 30, wide * 9]:
            n = 0
            want = []
            for i in range(len(text)):
                one = text[i : i + 1]
                n += str.upper(one) == one
                n += 100 * (str.lower(one) == "k")
                want += [str.upper(one), str.lower(one)]
            self.again((n, "".join(want)), each_cased, text)

    def test_each_until(self):
        for text, at in [("x" * 50 + "y", 50), ("\u00e9x\U0001f600y", 3)]:
            for _ in range(ROUNDS):
                with self.assertRaises(ValueError) as caught:
                    each_until(text, "y")
                self.assertEqual(caught.exception.args, (at, "y"))

    def test_each_stepping(self):
        for text in ["abcdefg" * 40, "ab\u00e9d\U0001f600fg" * 40]:
            self.again(text[15::16], each_stepping, text)

    def test_each_yielded(self):
        for text in ["ab cd " * 20, "\u00e9 \u4e2dz " * 20]:
            want = [c for c in text if c != " "]
            for _ in range(ROUNDS):
                self.assertEqual(list(each_yielded(text)), want)

    def test_in_field(self):
        self.again(20 + 400, in_field, Box("abb" * 20))
        self.again(20 + 200, in_field, Box("ab\u00e9" * 20))
        self.again(3 + 20, in_field, Box(["a", "a", "b", "b", "a"]))

    def test_iterates_anything(self):
        def count(xs):
            n = 0
            for c in xs:
                if c == "a":
                    n += 1
            return n

        self.again(20, count, "abc" * 20)
        self.again(1, count, ["a", "b", 3])
        self.again(1, count, {"a": 1, "b": 2})
        self.again(3, count, Text("aba" + "a"))
        self.again(20, count, "a\u0101c" * 20)

    def test_frame_locals(self):
        # The values a frame shows while its loop runs compiled.
        def seen(s):
            got = []
            for i in range(len(s)):
                c = s[i]
                if i == len(s) - 1:
                    got.append(sys._getframe().f_locals["c"])
            return got

        self.again(["z"], seen, "abc" * 40 + "z")
        self.again(["\u4e2d"], seen, "abc" * 40 + "\u4e2d")

    def test_identity(self):
        # A character read twice is an equal string, whatever it's asked.
        def same(s):
            n = 0
            for i in range(len(s)):
                c = s[i]
                if c is None:
                    n += 1000
                if type(c) is str and hash(c) == hash(s[i]):
                    n += 1
            return n

        self.again(90, same, "abc" * 30)


if __name__ == "__main__":
    unittest.main()
