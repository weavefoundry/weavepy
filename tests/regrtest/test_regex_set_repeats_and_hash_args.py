"""Case-insensitive set repeats, capturing groups inside repeats and
anchored alternations in the regular expression engine, BLAKE2
constructors without parameters, hashlib's argument errors, Latin-1
encoding, cmath's unary functions in loops, and csv writer rows."""

import cmath
import csv
import hashlib
import io
import math
import re
import unittest


class IgnoreCaseRepeatTests(unittest.TestCase):
    def test_ascii_and_unicode_sets(self):
        self.assertEqual(re.match(r"[a-z]+", "HeLLo_World", re.I).group(), "HeLLo")
        self.assertEqual(re.match(r"[_a-z][_a-z0-9]*", "Hello_World9!", re.I).group(), "Hello_World9")
        self.assertEqual(re.match(r"(?a:[_a-z][_a-z0-9]*)", "Hello_World9!", re.I).group(), "Hello_World9")
        self.assertEqual(re.match(r"[k]+", "kK\u212aX", re.I).group(), "kK\u212a")
        self.assertEqual(re.match(r"[k]+", "kK\u212aX", re.I | re.A).group(), "kK")
        self.assertEqual(re.match(r"[\u00e0-\u00ff]+", "\u00c0\u00e0\u00dfx", re.I).group(), "\u00c0\u00e0")
        self.assertEqual(re.match(r"[^a-z]+", "12ABc", re.I).group(), "12")
        self.assertEqual(re.match(r"[a-z]*?\d", "abC1", re.I).group(), "abC1")
        self.assertEqual(re.match(r"[a-z]{2,4}", "ABCDEF", re.I).group(), "ABCD")
        self.assertEqual(re.match(r"[a-z]++c", "abc", re.I), None)
        self.assertEqual(re.match(rb"[a-z]+", b"AbC\xc0", re.I).group(), b"AbC")
        self.assertEqual(re.findall(r"[a-c]+", "xAbCyCBAz", re.I), ["AbC", "CBA"])

    def test_template_substitute(self):
        import string

        t = string.Template("$a-${B}-$c_1 $$")
        self.assertEqual(t.substitute(a=1, B=2, c_1=3), "1-2-3 $")
        self.assertEqual(t.safe_substitute(a=1), "1-${B}-$c_1 $")


class GroupRepeatTests(unittest.TestCase):
    def test_groups_inside_repeats(self):
        self.assertEqual(re.match(r"(abc)+", "abcabcabx").groups(), ("abc",))
        self.assertEqual(re.match(r"(a|b|c)*", "abcabd").span(), (0, 5))
        self.assertEqual(re.match(r"(a|b|c)*", "abcabd").group(1), "b")
        self.assertEqual(re.match(r"((a)|(b))+", "abab").groups(), ("b", "a", "b"))
        self.assertEqual(re.match(r"(a|ab)(c|bcd)*(d*)", "abcd").groups(), ("a", "bcd", ""))
        self.assertEqual(re.match(r"(?:(a)|(b))*", "ab").groups(), ("a", "b"))
        self.assertEqual(re.match(r"(a(b)?)+", "aba").groups(), ("a", "b"))
        self.assertEqual(re.match(r"((ab)*c)+", "ababcabc").groups(), ("abc", "ab"))
        self.assertEqual(re.match(r"(x)?(a|b)*?c", "abbc").groups(), (None, "b"))
        m = re.match(r"((((((((((a))))))))))+", "aaa")
        self.assertEqual(m.span(), (0, 3))
        self.assertEqual(m.groups(), ("a",) * 10)
        self.assertEqual(re.fullmatch(r"(a+|b+)*c", "aabbc").group(1), "bb")
        self.assertIsNone(re.fullmatch(r"(a+|b+)*c", "aabbd"))


class AnchoredAlternationTests(unittest.TestCase):
    def test_boundaries_before_alternatives(self):
        text = "the fox and the dog saw a catdog and a cat"
        self.assertEqual(re.findall(r"\b(?:fox|dog|cat)\b", text), ["fox", "dog", "cat"])
        self.assertEqual(re.findall(r"\b(fox|dog|cat)", text), ["fox", "dog", "cat", "cat"])
        self.assertEqual(re.findall(r"\B(?:og|at)", text), ["og", "at", "og", "at"])
        self.assertEqual(re.findall(r"(?i)\b(?:FOX|DOG)\b", text), ["fox", "dog"])
        self.assertEqual(re.sub(r"\b(?:a|the)\b", "_", text), "_ fox and _ dog saw _ catdog and _ cat")
        self.assertEqual(re.findall(r"\b(?:\d+|x)", "x1 22 y3"), ["x", "22"])
        self.assertEqual(re.findall(r"\b(?:\u00e9t\u00e9|caf)", "\u00e9t\u00e9 caf\u00e9"), ["\u00e9t\u00e9", "caf"])

    def test_start_anchors_keep_one_attempt(self):
        self.assertIsNone(re.search(r"^a", "ba" * 50))
        self.assertIsNone(re.search(r"\Aa", "ba" * 50))
        self.assertEqual(re.search(r"^a", "ab").span(), (0, 1))
        self.assertEqual(re.findall(r"(?m)^(?:ab|b)", "ab\nbb\ncab"), ["ab", "b"])
        self.assertEqual(re.findall(r"a$|b$", "ab\nab"), ["b"])
        self.assertEqual(re.findall(r"(?m)(?:a|b)$", "ab\nab"), ["b", "b"])


class HashArgumentTests(unittest.TestCase):
    def test_blake2_defaults(self):
        for f, size in ((hashlib.blake2b, 64), (hashlib.blake2s, 32)):
            with self.subTest(f=f.__name__):
                self.assertEqual(f(b"abc").digest(), f(data=b"abc").digest())
                self.assertEqual(f(b"abc").hexdigest(), f(b"abc", digest_size=size).hexdigest())
                self.assertEqual(f().digest(), f(b"").digest())
                self.assertEqual(f(bytearray(b"q")).digest(), f(memoryview(b"q")).digest())
                h = f(b"a")
                h.update(b"b")
                self.assertEqual(h.digest(), f(b"ab").digest())
                self.assertEqual(h.copy().digest(), h.digest())
                self.assertEqual(f(b"k", digest_size=20).digest_size, 20)

    def test_errors(self):
        for f in (hashlib.md5, hashlib.sha256, hashlib.blake2b, hashlib.blake2s):
            with self.subTest(f=f.__name__):
                for bad in (None, 1, [1]):
                    with self.assertRaisesRegex(TypeError, "buffer API"):
                        f(bad)
                with self.assertRaisesRegex(TypeError, "buffer API"):
                    f(data=None)
                with self.assertRaisesRegex(TypeError, "Strings must be encoded"):
                    f("s")
                with self.assertRaisesRegex(TypeError, r"at most 1 positional argument \("):
                    f(b"", b"")
        h = hashlib.md5()
        with self.assertRaisesRegex(TypeError, "buffer API"):
            h.update(None)
        with self.assertRaises(TypeError):
            hashlib.new("md5", None)


class Latin1EncodeTests(unittest.TestCase):
    def test_round_trips(self):
        for n in range(0, 40):
            s = "".join(chr((i * 37) % 256) for i in range(n))
            with self.subTest(n=n):
                b = s.encode("latin-1")
                self.assertEqual(len(b), n)
                self.assertEqual(b.decode("latin-1"), s)
        self.assertEqual(("abcdefg\u00ff" * 3).encode("latin-1"), b"abcdefg\xff" * 3)

    def test_unencodable(self):
        for s, at in (("abc\u0100", 3), ("x" * 9 + "\u0101", 9), ("\u20ac", 0), ("abcdefgh\u00e9\u4e2d", 9)):
            with self.subTest(s=s):
                with self.assertRaises(UnicodeEncodeError) as cm:
                    s.encode("latin-1")
                self.assertEqual(cm.exception.start, at)
        self.assertEqual("a\u0100b".encode("latin-1", "replace"), b"a?b")


class CmathLoopTests(unittest.TestCase):
    def test_values_and_errors_in_a_loop(self):
        got = []
        for v in (4, -4, 2.25, -0.0, 1j, 3 + 4j, True):
            for _ in range(3):
                got.append(cmath.sqrt(v))
        self.assertEqual(got[0], 2 + 0j)
        self.assertEqual(got[3], 2j)
        self.assertEqual(got[6], 1.5 + 0j)
        self.assertEqual(got[15], 2 + 1j)
        self.assertEqual(got[18], 1 + 0j)
        self.assertEqual(math.copysign(1.0, cmath.sqrt(complex(0.0, -0.0)).imag), -1.0)
        for _ in range(3):
            with self.assertRaises(OverflowError):
                cmath.exp(1000)
            with self.assertRaises(ValueError):
                cmath.atanh(1)
            with self.assertRaises(TypeError):
                cmath.sin("x")
        self.assertTrue(math.isnan(cmath.cos(float("nan")).real))
        self.assertEqual(cmath.tanh(0), 0j)

    def test_operands_with_hooks(self):
        class C:
            def __complex__(self):
                return 2 + 0j

        class F:
            def __float__(self):
                return 9.0

        for _ in range(3):
            self.assertEqual(cmath.sqrt(C()), cmath.sqrt(2))
            self.assertEqual(cmath.sqrt(F()), 3 + 0j)


class CsvWriterTests(unittest.TestCase):
    def test_rows(self):
        buf = io.StringIO()
        w = csv.writer(buf)
        for _ in range(3):
            w.writerow(["a", "b,c", 'd"e', 1, 2.5, None, True, ""])
        w.writerows([("x" * 300, "y"), []])
        lines = buf.getvalue().split("\r\n")
        self.assertEqual(lines[0], 'a,"b,c","d""e",1,2.5,,True,')
        self.assertEqual(lines[3], "x" * 300 + ",y")
        self.assertEqual(lines[4], "")
        self.assertEqual(w.dialect.delimiter, ",")

    def test_write_attribute_and_errors(self):
        out = []

        class Sink:
            def write(self, s):
                out.append(s)
                return len(s)

        w = csv.writer(Sink(), lineterminator="\n", quoting=csv.QUOTE_ALL)
        w.writerow(("p", 3))
        self.assertEqual(out, ['"p","3"\n'])
        self.assertEqual(w.dialect.lineterminator, "\n")
        with self.assertRaises(csv.Error):
            csv.writer(io.StringIO(), quoting=csv.QUOTE_NONE).writerow(["a,b"])
        with self.assertRaises(csv.Error):
            csv.writer(io.StringIO()).writerow(1)


if __name__ == "__main__":
    unittest.main()
