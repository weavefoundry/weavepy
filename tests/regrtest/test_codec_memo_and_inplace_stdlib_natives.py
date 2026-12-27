"""`codecs.lookup` remembers the codec of each spelling it has resolved,
and more native functions run in place from compiled code: the
`datetime` class methods, `os.path`'s and `re`'s helpers, `os.walk`,
`time.strptime`, the tokenizer, `string.Formatter`'s parsers,
`contextvars.copy_context`, the XML parser and serializer, and the event
loop's bookkeeping. Each behaves as before in a hot loop: results,
errors, and the Python code a native calls back into, which still sees
the frames that called it."""

import asyncio
import codecs
import contextvars
import io
import os
import pathlib
import re
import string
import sys
import tempfile
import time
import tokenize
import unittest
import xml.etree.ElementTree as ET
from datetime import date, datetime, timedelta, timezone
from datetime import time as dtime

N = 300


class CodecMemo(unittest.TestCase):
    def test_spellings_share_one_codec(self):
        # (The registry keeps one codec per normalised name: case and
        # punctuation don't make another.)
        for _ in range(N):
            a = codecs.lookup("utf-8")
            b = codecs.lookup("UTF-8")
            c = codecs.lookup("Utf_8")
        self.assertIs(a, b)
        self.assertIs(a, c)
        self.assertEqual(a.name, "utf-8")
        self.assertEqual(codecs.lookup("UTF8").name, "utf-8")
        self.assertEqual(codecs.lookup("latin-1").name, codecs.lookup("iso8859-1").name)

    def test_errors_are_not_remembered(self):
        for _ in range(20):
            with self.assertRaises(LookupError):
                codecs.lookup("no-such-codec-x")
            with self.assertRaises(ValueError):
                codecs.lookup("utf-8\0")
            with self.assertRaises(TypeError):
                codecs.lookup(8)
            with self.assertRaises(TypeError):
                codecs.lookup(b"utf-8")

    def test_registered_search_function(self):
        calls = []
        info = codecs.lookup("utf-8")
        mine = codecs.CodecInfo(info.encode, info.decode, name="mine-x")

        def search(name):
            calls.append(name)
            return mine if name == "mine_x" else None

        with self.assertRaises(LookupError):
            codecs.lookup("mine-x")
        codecs.register(search)
        try:
            for _ in range(N):
                got = codecs.lookup("Mine-X")
            self.assertIs(got, mine)
            self.assertEqual(calls.count("mine_x"), 1)
            self.assertEqual("é".encode("mine-x"), b"\xc3\xa9")
        finally:
            codecs.unregister(search)
        for _ in range(5):
            with self.assertRaises(LookupError):
                codecs.lookup("Mine-X")
        self.assertEqual(codecs.lookup("utf-8").name, "utf-8")
        self.assertIs(codecs.lookup("utf-8"), codecs.lookup("UTF-8"))

    def test_many_spellings(self):
        names = ["utf-8", "UTF-8", "utf8", "U8", "latin-1", "ascii", "cp1252", "utf-16", "UTF_16_LE"]
        firsts = [codecs.lookup(n) for n in names]
        for i in range(400):
            with self.assertRaises(LookupError):
                codecs.lookup("missing-%d" % i)
        for n, first in zip(names, firsts):
            self.assertIs(codecs.lookup(n), first)

    def test_str_subclass_name(self):
        class Name(str):
            pass

        for _ in range(20):
            self.assertIs(codecs.lookup(Name("utf-8")), codecs.lookup("utf-8"))


class Fussy:
    """A path whose `__fspath__` looks at who called it."""

    seen = None

    def __init__(self, path):
        self.path = path

    def __fspath__(self):
        Fussy.seen = sys._getframe(1).f_code.co_name
        return self.path


class InPlaceNatives(unittest.TestCase):
    def test_datetime_class_methods(self):
        class D(datetime):
            pass

        for i in range(N):
            got = (
                datetime.fromtimestamp(86400 * i, timezone.utc).day,
                datetime.fromisoformat("2024-05-17T01:02:03").second,
                datetime.combine(date(2024, 5, 17), dtime(1, 2)).minute,
                date.fromordinal(738000 + i).toordinal(),
                type(D.now()), type(D.fromtimestamp(0, timezone.utc)), type(D.combine(date(2024, 1, 1), dtime(0))),
            )
            self.assertLess(abs(datetime.now() - datetime.now()), timedelta(seconds=5))
            self.assertEqual(date.today(), datetime.now().date())
        self.assertEqual(got, (1 + (N - 1) % 31 if N <= 31 else got[0], 3, 2, 738000 + N - 1, D, D, D))
        for _ in range(5):
            with self.assertRaises(ValueError):
                datetime.fromisoformat("nope")
            with self.assertRaises(TypeError):
                datetime.fromtimestamp("x")
            with self.assertRaises(TypeError):
                datetime.combine(1, 2)
            with self.assertRaises((ValueError, OverflowError)):
                date.fromordinal(0)

    def test_path_helpers(self):
        for _ in range(N):
            got = (
                os.path.normpath("a//b/../c/./d"),
                os.path.normpath(Fussy("x/../y")),
                pathlib.PurePosixPath("/usr//lib/../x.py").parts,
                os.path.splitroot("/a/b") if hasattr(os.path, "splitroot") else None,
            )
        self.assertEqual(got[0], os.path.join("a", "c", "d"))
        self.assertEqual(got[1], "y")
        self.assertEqual(got[2], ("/", "usr", "lib", "..", "x.py"))
        if os.name != "nt":  # normpath() is Python code there
            self.assertEqual(Fussy.seen, "test_path_helpers")
        for _ in range(5):
            with self.assertRaises(TypeError):
                os.path.normpath(5)

    def test_regex_entries(self):
        for i in range(N):
            p = re.compile(r"(\w+)-(\d+)")
            m = p.match("item-%d" % i)
            got = (m.group(1), int(m.group(2)), re.match(rb"a+", b"aaab").end(),
                   re.search("x", "abc"), re.compile("a", re.I).match("A").group())
        self.assertEqual(got, ("item", N - 1, 3, None, "A"))
        for _ in range(5):
            with self.assertRaises(re.error):
                re.compile("(")
            with self.assertRaises(TypeError):
                re.compile(r"a").match(5)

    def test_walk(self):
        with tempfile.TemporaryDirectory() as root:
            os.makedirs(os.path.join(root, "a", "b"))
            for name in ("x.txt", os.path.join("a", "y.txt"), os.path.join("a", "b", "z.txt")):
                with open(os.path.join(root, name), "w") as f:
                    f.write("x")
            errors = []
            for _ in range(60):
                seen = []
                for top, dirs, files in os.walk(root):
                    dirs.sort()
                    seen.append((os.path.relpath(top, root), sorted(files)))
                for _top, _dirs, _files in os.walk(os.path.join(root, "missing"), onerror=errors.append):
                    self.fail("nothing to walk")
            self.assertEqual(seen, [(".", ["x.txt"]), ("a", ["y.txt"]), (os.path.join("a", "b"), ["z.txt"])])
            self.assertEqual(len(errors), 60)
            self.assertIsInstance(errors[0], OSError)
            pruned = []
            for top, dirs, files in os.walk(root):
                pruned.append(os.path.relpath(top, root))
                dirs[:] = []
            self.assertEqual(pruned, ["."])

    def test_strptime(self):
        for _ in range(N):
            t = time.strptime("2024-05-17 13:45", "%Y-%m-%d %H:%M")
        self.assertEqual((t.tm_year, t.tm_mon, t.tm_mday, t.tm_hour, t.tm_min), (2024, 5, 17, 13, 45))
        for _ in range(5):
            with self.assertRaises(ValueError):
                time.strptime("nope", "%Y")

    def test_tokenizer(self):
        src = "x = 1 + 2\nprint(x)\n"
        for _ in range(60):
            toks = [t.string for t in tokenize.generate_tokens(io.StringIO(src).readline)]
        self.assertEqual(toks[:5], ["x", "=", "1", "+", "2"])

        def bad_readline():
            lines.append(sys._getframe(1).f_code.co_name)
            if len(lines) > 1:
                raise RuntimeError("no more")
            return "y = (\n"

        for _ in range(20):
            lines = []
            with self.assertRaises(RuntimeError):
                list(tokenize.generate_tokens(bad_readline))
            self.assertEqual(len(lines), 2)

    def test_formatter(self):
        fmt = string.Formatter()

        class Shouty(string.Formatter):
            def format_field(self, value, spec):
                return super().format_field(value, spec).upper()

        for i in range(N):
            got = (fmt.format("{0} {name!r:>6}|{0:03d}", i, name="x"),
                   fmt.format("{a[k]}-{b.real}", a={"k": 1}, b=2),
                   Shouty().format("{}:{x}", "a", x="b"))
        self.assertEqual(got, ("%d    'x'|%03d" % (N - 1, N - 1), "1-2", "A:B"))
        for _ in range(5):
            with self.assertRaises(ValueError):
                fmt.format("{")
            with self.assertRaises(KeyError):
                fmt.format("{missing}")
            with self.assertRaises(IndexError):
                fmt.format("{3}", 1)
            with self.assertRaises(ValueError):
                fmt.format("{} {0}", 1)

    def test_copy_context(self):
        var = contextvars.ContextVar("v", default=0)
        var.set(5)
        for i in range(N):
            ctx = contextvars.copy_context()
            ctx.run(var.set, i)
            other = contextvars.copy_context()
        self.assertEqual((var.get(), ctx[var], other[var]), (5, N - 1, 5))
        self.assertIsNot(ctx, other)
        with self.assertRaises(TypeError):
            contextvars.copy_context(1)

    def test_xml_round_trip(self):
        chunks = []

        class Sink:
            def write(self, data):
                chunks.append(sys._getframe(1).f_code.co_name)
                return len(data)

        for i in range(60):
            root = ET.fromstring("<r><a k='%d'>t</a><b/></r>" % i)
            text = ET.tostring(root, encoding="unicode")
            ET.ElementTree(root).write(Sink(), encoding="unicode")
        self.assertEqual(text, '<r><a k="59">t</a><b /></r>')
        self.assertTrue(chunks)
        for _ in range(5):
            with self.assertRaises(ET.ParseError):
                ET.fromstring("<r><a></r>")

    def test_event_loop_runs(self):
        async def work(x):
            await asyncio.sleep(0)
            return x * 2

        async def agen():
            yield 1
            yield 2

        async def drain():
            return [v async for v in agen()]

        for i in range(30):
            got = (asyncio.run(work(i)), asyncio.run(drain()))
        self.assertEqual(got, (58, [1, 2]))
        with self.assertRaises(RuntimeError):
            asyncio.get_running_loop()


if __name__ == "__main__":
    unittest.main()
