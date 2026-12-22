"""`tokenize` reads a line only when a token needs it."""

import datetime
import io
import token
import tokenize
import unittest
import zlib


class LazyTokenizerTest(unittest.TestCase):
    def reader(self, lines, log):
        it = iter(lines)

        def readline():
            line = next(it, "")
            log.append(line)
            return line

        return readline

    def test_reads_as_needed(self):
        lines = ["a = 1\n", "b = (2,\n", "     3)\n", "c = 4\n"]
        log = []
        tokens = tokenize.generate_tokens(self.reader(lines, log))
        seen = {}
        for t in tokens:
            seen[t.string] = len(log)
        self.assertEqual(seen["a"], 1)
        self.assertEqual(seen["b"], 2)
        self.assertEqual(seen["3"], 3)
        self.assertEqual(seen["c"], 4)

    def test_stops_early(self):
        def lines():
            yield "x = 1\n"
            yield "y = 2\n"
            raise AssertionError("read too far")

        tokens = tokenize.generate_tokens(lines().__next__)
        got = [next(tokens).string for _ in range(8)]
        self.assertEqual(got, ["x", "=", "1", "\n", "y", "=", "2", "\n"])

    def test_error_comes_after_its_tokens(self):
        for bad, kind in ("$\n", tokenize.TokenError), ("(\n", tokenize.TokenError):
            tokens = tokenize.generate_tokens(io.StringIO("ok = 1\n" + bad).readline)
            got = [next(tokens).string for _ in range(4)]
            self.assertEqual(got, ["ok", "=", "1", "\n"])
            if bad == "(\n":
                self.assertEqual(next(tokens).string, "(")
                with self.assertRaises(kind):
                    list(tokens)

    def test_readline_raises(self):
        def readline():
            if log:
                raise KeyError("gone")
            log.append(1)
            return "a = 1\n"

        log = []
        tokens = tokenize.generate_tokens(readline)
        self.assertEqual([next(tokens).string for _ in range(4)], ["a", "=", "1", "\n"])
        self.assertRaises(KeyError, next, tokens)
        self.assertRaises(StopIteration, next, tokens)

    def test_bad_lines(self):
        self.assertRaises(
            TypeError, next, tokenize.generate_tokens(lambda: b"bytes\n")
        )
        # The end of the input as `StopIteration`.
        got = list(tokenize.generate_tokens(iter(["a\n"]).__next__))
        self.assertEqual([t.string for t in got], ["a", "\n", ""])

    def test_lines_and_positions(self):
        src = (
            "def f(x):\n    '''doc\n    \u00e9t\u00e9'''\n"
            "    return f'{x!r:>{4}} \u4e16' + x  # c\u00f4t\u00e9\n\nif 1:\n  y = 2"
        )
        lines = src.splitlines(True)
        got = list(tokenize.generate_tokens(io.StringIO(src).readline))
        for t in got:
            (r0, c0), (r1, c1) = t.start, t.end
            if t.type in (token.NAME, token.NUMBER, token.OP, tokenize.COMMENT):
                self.assertEqual(r0, r1)
                self.assertEqual(lines[r0 - 1][c0:c1], t.string)
                self.assertEqual(t.line, lines[r0 - 1])
            if t.type == token.STRING:
                self.assertEqual(t.line, "".join(lines[r0 - 1 : r1]))
        data = src.encode()
        as_bytes = list(tokenize.tokenize(io.BytesIO(data).readline))
        self.assertEqual(as_bytes[0].string, "utf-8")
        self.assertEqual(as_bytes[1:], got)


class StrftimeTest(unittest.TestCase):
    """Names of days and months, for each class that formats."""

    def test_names(self):
        d = datetime.datetime(2024, 5, 6, 17, 8, 9, 45)
        fmt = "%a %A %b %B %d %j %U %w %W %y %Y %H %I %p %M %S %f|%%|%z%Z|"
        want = (
            "Mon Monday May May 06 127 18 1 19 24 2024 17 05 PM 08 09 000045|%||"
        )
        self.assertEqual(d.strftime(fmt), want)
        self.assertEqual(format(d, fmt), want)
        self.assertEqual(f"{d:%a, %d %b}", "Mon, 06 May")
        self.assertEqual(d.date().strftime("%a %b %H:%M"), "Mon May 00:00")
        self.assertEqual(d.time().strftime("%a %b %Y %I:%M %p"), "Mon Jan 1900 05:08 PM")

    def test_weekdays(self):
        day = datetime.date(1999, 12, 26)
        names = "Sun Mon Tue Wed Thu Fri Sat".split()
        for i in range(800):
            d = day + datetime.timedelta(i)
            self.assertEqual(d.strftime("%a %w"), "%s %d" % (names[i % 7], i % 7))
            jan1 = datetime.date(d.year, 1, 1)
            self.assertEqual(d.strftime("%j %b")[:3], "%03d" % ((d - jan1).days + 1))

    def test_offsets(self):
        tz = datetime.timezone(datetime.timedelta(hours=5, minutes=30))
        d = datetime.datetime(2024, 2, 29, 1, 2, 3, tzinfo=tz)
        self.assertEqual(d.strftime("%a %z %:z %Z"), "Thu +0530 +05:30 UTC+05:30")
        self.assertEqual(d.timetz().strftime("%z %H"), "+0530 01")

    def test_early_years(self):
        d = datetime.date(985, 3, 4)
        self.assertEqual(d.strftime("%Y %b"), "0985 Mar")
        self.assertEqual(datetime.date(1, 1, 1).strftime("%a %Y"), "Mon 0001")

    def test_text_kept(self):
        d = datetime.date(2024, 5, 6)
        self.assertEqual(d.strftime("\u4e16 %a \u754c %d"), "\u4e16 Mon \u754c 06")
        self.assertEqual(d.strftime(""), "")
        self.assertEqual(d.strftime("%%a %a%%"), "%a Mon%")


class CompressorReuseTest(unittest.TestCase):
    """A compressor made after another died starts afresh."""

    def test_fresh(self):
        data = b"some text to compress, some text again " * 50
        want = {}
        for _ in range(4):
            for args in (6,), (9,), (1, zlib.DEFLATED, -15), (6, zlib.DEFLATED, 31):
                c = zlib.compressobj(*args)
                out = c.compress(data) + c.flush()
                self.assertEqual(want.setdefault(args, out), out)
                wbits = args[2] if len(args) > 2 else 15
                self.assertEqual(zlib.decompress(out, wbits), data)
                # One left half way.
                c = zlib.compressobj(*args)
                c.compress(b"dropped" * 1000)
                del c

    def test_dictionary(self):
        data = b"some text to compress"
        plain = zlib.compressobj()
        want = plain.compress(data) + plain.flush()
        del plain
        for _ in range(3):
            c = zlib.compressobj(zdict=data)
            small = c.compress(data) + c.flush()
            d = zlib.decompressobj(zdict=data)
            self.assertEqual(d.decompress(small) + d.flush(), data)
            del c
            c = zlib.compressobj()
            self.assertEqual(c.compress(data) + c.flush(), want)
            del c


if __name__ == "__main__":
    unittest.main()
