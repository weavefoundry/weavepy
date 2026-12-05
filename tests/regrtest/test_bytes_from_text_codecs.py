"""`bytes(text, encoding[, errors])` and `bytearray(...)` of the same
arguments keep CPython's results and errors when compiled code encodes the
text directly: plain codecs and their aliases, text no codec can encode,
error handlers, subclasses, and keywords."""

import unittest

N = 3000


def repeat(f):
    """`f()` run often enough for compiled code to take the call; every
    result must be the first one, of the same type."""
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


class B(bytes):
    pass


class BA(bytearray):
    pass


class S(str):
    pass


class BytesFromTextTests(unittest.TestCase):
    def test_plain_codecs(self):
        for enc in ("utf-8", "utf8", "UTF-8", "ascii", "latin-1", "latin1", "iso-8859-1"):
            self.assertEqual(repeat(lambda: bytes("abc,1", enc)), b"abc,1", enc)
            self.assertEqual(repeat(lambda: bytearray("abc,1", enc)), bytearray(b"abc,1"), enc)
        self.assertEqual(repeat(lambda: bytes("h\xe9€", "utf-8")), b"h\xc3\xa9\xe2\x82\xac")
        self.assertEqual(repeat(lambda: bytes("h\xe9", "latin-1")), b"h\xe9")
        self.assertEqual(repeat(lambda: bytes("", "utf-8")), b"")
        self.assertEqual(repeat(lambda: bytes("abc", "utf-16-le")), b"a\0b\0c\0")
        self.assertEqual(repeat(lambda: bytes("abc", "cp1252")), b"abc")

    def test_fresh_bytearray(self):
        a = bytearray("ab", "utf-8")
        b = bytearray("ab", "utf-8")
        self.assertIsNot(a, b)
        a.append(0x63)
        self.assertEqual((a, b), (bytearray(b"abc"), bytearray(b"ab")))

    def test_error_handlers(self):
        self.assertEqual(repeat(lambda: bytes("a\xe9b", "ascii", "ignore")), b"ab")
        self.assertEqual(repeat(lambda: bytes("a\xe9b", "ascii", "replace")), b"a?b")
        self.assertEqual(repeat(lambda: bytes("a€b", "latin-1", "xmlcharrefreplace")),
                         b"a&#8364;b")
        self.assertEqual(repeat(lambda: bytes("ab", "utf-8", "strict")), b"ab")
        self.assertEqual(repeat(lambda: bytes("\ud800", "utf-8", "surrogatepass")),
                         b"\xed\xa0\x80")

    def test_unencodable(self):
        e = raises(lambda: bytes("a\xe9", "ascii"))
        self.assertIs(e[0], UnicodeEncodeError)
        e = raises(lambda: bytes("a€", "latin-1"))
        self.assertIs(e[0], UnicodeEncodeError)
        e = raises(lambda: bytearray("a€", "latin-1"))
        self.assertIs(e[0], UnicodeEncodeError)
        e = raises(lambda: bytes("\ud800", "utf-8"))
        self.assertIs(e[0], UnicodeEncodeError)

    def test_bad_arguments(self):
        self.assertIs(raises(lambda: bytes("a", "no-such-codec"))[0], LookupError)
        # (A handler is looked up only when a character needs it.)
        self.assertEqual(repeat(lambda: bytes("a", "ascii", "no-such-handler")), b"a")
        self.assertIs(raises(lambda: bytes("a\xe9", "ascii", "no-such-handler"))[0], LookupError)
        self.assertEqual(raises(lambda: bytes("a")),
                         (TypeError, "string argument without an encoding"))
        self.assertIs(raises(lambda: bytes("a", "utf-8", "strict", 1))[0], TypeError)
        self.assertIs(raises(lambda: bytes(b"a", "utf-8"))[0], TypeError)

    def test_subclasses_and_keywords(self):
        self.assertEqual(repeat(lambda: B("ab", "utf-8")), B(b"ab"))
        self.assertEqual(repeat(lambda: BA("ab", "utf-8")), BA(b"ab"))
        self.assertEqual(repeat(lambda: bytes(S("ab"), "utf-8")), b"ab")
        self.assertEqual(repeat(lambda: bytes("ab", encoding="utf-8")), b"ab")
        self.assertEqual(repeat(lambda: bytes("a\xe9", encoding="ascii", errors="ignore")), b"a")
        self.assertEqual(repeat(lambda: bytearray(source="ab", encoding="latin-1")),
                         bytearray(b"ab"))


if __name__ == "__main__":
    unittest.main()
