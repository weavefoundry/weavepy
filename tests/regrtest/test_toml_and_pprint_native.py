"""tomllib and pprint over fixed documents: values, messages, layouts, and
the hooks a program can replace."""
import collections
import dataclasses
import datetime
import io
import pprint
import tomllib
import types
import unittest

DOC = '''
# a comment
title = "TOML \\u00e9 \\t tab"
'quoted key' = 'lit\\eral'
dotted.a.b = 1
dotted.a.c = 0x_bad_ = 1
'''

GOOD = """
title = "TOML \\u00e9\\ttab"  # trailing
'quoted key' = 'lit\\eral'
dotted.a.b = 1
dotted.a."c d" = -0
ints = [1_000, +5, 0xff, 0o17, 0b101,]
floats = [1.5, -2e3, 1_0.5E-2, inf, -inf]
flags = [true, false]
multi = \"\"\"
one \\
   two
three\"\"\"
raw = '''
a\\b'''
point = { x = 1, y = { z = "deep" } }
when = 2024-02-29T12:30:45.123456+02:30
utc = 2024-02-29 12:30:45Z
local = 2024-02-29T12:30:45
day = 2024-02-29
time = 07:32:00.5

[table]
key = "v"
[table.sub]
key = [[1, 2], ["a", []]]

[[items]]
name = "a"
[[items.parts]]
n = 1
[[items.parts]]
n = 2
[[items]]
name = "b"
"""

BAD = (
    ("a = ", "Invalid value (at end of document)"),
    ("a = 1\na = 2", "Cannot overwrite a value (at end of document)"),
    ("a", "Expected '=' after a key in a key/value pair (at end of document)"),
    ("[a]\n[a]", "Cannot declare ('a',) twice (at line 2, column 3)"),
    ("a = [1, 2", "Unclosed array (at end of document)"),
    ("a = 'x\n'", "Found invalid character '\\n' (at line 1, column 7)"),
    ('a = "x', "Unterminated string (at end of document)"),
    ('a = "\\q"', "Unescaped '\\' in a string (at line 1, column 8)"),
    ("a = 1 b = 2", "Expected newline or end of document after a statement (at line 1, column 7)"),
    ("a = {x = 1, x = 2}", "Duplicate inline table key 'x' (at line 1, column 18)"),
    ("a = 2024-13-01", "Expected newline or end of document after a statement (at line 1, column 9)"),
    ("a = 2024-02-30\n", "Invalid date or datetime (at line 1, column 5)"),
    ("= 1", "Invalid statement (at line 1, column 1)"),
    ("a = 01", "Expected newline or end of document after a statement (at line 1, column 6)"),
)


class TomlTests(unittest.TestCase):
    def test_document(self):
        got = tomllib.loads(GOOD)
        tz = datetime.timezone(datetime.timedelta(hours=2, minutes=30))
        self.assertEqual(got["title"], "TOML \u00e9\ttab")
        self.assertEqual(got["quoted key"], "lit\\eral")
        self.assertEqual(got["dotted"], {"a": {"b": 1, "c d": 0}})
        self.assertEqual(got["ints"], [1000, 5, 255, 15, 5])
        self.assertEqual(got["floats"], [1.5, -2000.0, 0.105, float("inf"), -float("inf")])
        self.assertEqual(got["flags"], [True, False])
        self.assertEqual(got["multi"], "one two\nthree")
        self.assertEqual(got["raw"], "a\\b")
        self.assertEqual(got["point"], {"x": 1, "y": {"z": "deep"}})
        self.assertEqual(got["when"], datetime.datetime(2024, 2, 29, 12, 30, 45, 123456, tz))
        self.assertEqual(got["utc"].tzinfo, datetime.timezone.utc)
        self.assertIsNone(got["local"].tzinfo)
        self.assertEqual(got["day"], datetime.date(2024, 2, 29))
        self.assertIs(type(got["day"]), datetime.date)
        self.assertEqual(got["time"], datetime.time(7, 32, 0, 500000))
        self.assertEqual(got["table"], {"key": "v", "sub": {"key": [[1, 2], ["a", []]]}})
        self.assertEqual(got["items"], [{"name": "a", "parts": [{"n": 1}, {"n": 2}]}, {"name": "b"}])
        self.assertEqual(list(got)[:4], ["title", "quoted key", "dotted", "ints"])

    def test_line_ends_and_files(self):
        self.assertEqual(tomllib.loads("a = 1\r\nb = '''x\r\ny'''\r\n"), {"a": 1, "b": "x\ny"})
        self.assertEqual(tomllib.load(io.BytesIO(GOOD.encode())), tomllib.loads(GOOD))
        self.assertEqual(tomllib.loads(""), {})
        with self.assertRaises(TypeError):
            tomllib.load(io.StringIO("a = 1"))
        with self.assertRaisesRegex(TypeError, "Expected str object, not 'bytes'"):
            tomllib.loads(b"a = 1")

    def test_errors(self):
        for text, message in BAD:
            with self.subTest(text=text):
                with self.assertRaises(tomllib.TOMLDecodeError) as cm:
                    tomllib.loads(text)
                self.assertEqual(str(cm.exception), message)
                self.assertEqual(cm.exception.doc, text)
        with self.assertRaises(tomllib.TOMLDecodeError):
            tomllib.loads(DOC)

    def test_parse_float(self):
        seen = []

        def parse(text):
            seen.append(text)
            return text

        got = tomllib.loads("a = 1.50\nb = [2e3, inf]\nc = 3", parse_float=parse)
        self.assertEqual(got, {"a": "1.50", "b": ["2e3", "inf"], "c": 3})
        self.assertEqual(seen, ["1.50", "2e3", "inf"])
        for bad in (lambda text: {}, lambda text: []):
            with self.assertRaisesRegex(ValueError, "must not return dicts or lists"):
                tomllib.loads("a = 1.5", parse_float=bad)

        def fails(text):
            raise KeyError(text)

        with self.assertRaisesRegex(KeyError, "1.5"):
            tomllib.loads("a = 1.5", parse_float=fails)

    def test_nesting(self):
        deep = "a = " + "[" * 60 + "]" * 60
        value = tomllib.loads(deep)["a"]
        for _ in range(59):
            (value,) = value
        self.assertEqual(value, [])
        with self.assertRaises(RecursionError):
            tomllib.loads("a = " + "[" * 200000 + "]" * 200000)


@dataclasses.dataclass
class Point:
    x: int
    names: list


class PprintTests(unittest.TestCase):
    def check(self, value, want, **options):
        self.assertEqual(pprint.pformat(value, **options), want)

    def test_short_and_long(self):
        self.check([1, "a", None, 2.5], "[1, 'a', None, 2.5]")
        self.check({"b": 1, "a": (2,)}, "{'a': (2,), 'b': 1}")
        self.check({"b": 1, "a": 2}, "{'b': 1, 'a': 2}", sort_dicts=False)
        self.check(list(range(12)), "[0,\n 1,\n 2,\n 3,\n 4,\n 5,\n 6,\n 7,\n 8,\n 9,\n 10,\n 11]", width=20)
        self.check(list(range(12)), "[0, 1, 2, 3, 4, 5,\n 6, 7, 8, 9, 10,\n 11]", width=20, compact=True)
        self.check({"key": ["aaaa", "bbbb"], "other": {"x": 1}},
                   "{'key': ['aaaa',\n         'bbbb'],\n 'other': {'x': 1}}", width=20)

    def test_indent_and_depth(self):
        self.check([[1, [2, [3]]]], "[[1, [...]]]", depth=2)
        self.check({"a": [1, 2], "b": [3, 4]},
                   "{   'a': [1, 2],\n    'b': [3, 4]}", indent=4, width=20)
        self.check([1000, 20000], "[1_000, 20_000]", underscore_numbers=True)

    def test_sets_and_mixed_keys(self):
        self.check({3}, "{3}")
        self.check(frozenset({"b"}), "frozenset({'b'})")
        self.check({"a", "b" * 10, "c" * 10}, "{'a',\n 'bbbbbbbbbb',\n 'cccccccccc'}", width=20)
        self.check(set(), "set()")
        self.check({2: 0, "a": 1, 1: 2}, "{1: 2, 2: 0, 'a': 1}")

    def test_strings(self):
        self.check("one two three four", "('one two '\n 'three '\n 'four')", width=12)
        self.check(b"0123456789" * 2, "(b'01234567'\n b'89012345'\n b'6789')", width=13)

    def test_other_types(self):
        self.check(collections.OrderedDict(a=1), "OrderedDict({'a': 1})")
        self.check(collections.deque(["a" * 8, "b" * 8]), "deque(['aaaaaaaa',\n       'bbbbbbbb'])", width=20)
        self.check(types.SimpleNamespace(a=1, b=[2]), "namespace(a=1, b=[2])")
        self.check(Point(1, ["a" * 9, "b" * 9]),
                   "Point(x=1,\n      names=['aaaaaaaaa',\n             'bbbbbbbbb'])", width=28)
        self.check(types.MappingProxyType({"a": 1}), "mappingproxy({'a': 1})")

    def test_recursion(self):
        a = [1]
        a.append(a)
        self.check(a, "[1, <Recursion on list with id=%d>]" % id(a))
        self.assertTrue(pprint.isrecursive(a))
        self.assertFalse(pprint.isreadable(a))
        self.assertTrue(pprint.isreadable([1, "a", {"b": (None,)}]))
        same = [2]
        self.check([same, same], "[[2], [2]]")

    def test_own_repr(self):
        class R(list):
            def __repr__(self):
                return "R!"

        class Fails:
            def __repr__(self):
                raise LookupError("repr")

        self.check([R([1]), 2], "[R!, 2]")
        with self.assertRaisesRegex(LookupError, "repr"):
            pprint.pformat([Fails()])

    def test_format_override(self):
        class P(pprint.PrettyPrinter):
            def format(self, value, context, maxlevels, level):
                if isinstance(value, int):
                    return "<%d>" % value, True, False
                return super().format(value, context, maxlevels, level)

        self.assertEqual(P().pformat([1, {"a": 2}]), "[<1>, {'a': <2>}]")

    def test_dispatch_override(self):
        class P(pprint.PrettyPrinter):
            _dispatch = pprint.PrettyPrinter._dispatch.copy()

            def _list(self, object, stream, indent, allowance, context, level):
                stream.write("LIST%d" % len(object))

            _dispatch[list.__repr__] = _list

        self.assertEqual(P(width=5).pformat({"a": list(range(9))}), "{'a': LIST9}")

    def test_stream(self):
        out = io.StringIO()
        pprint.pprint({"a": [1, 2]}, stream=out)
        pprint.pp({"b": 1, "a": 2}, stream=out)
        self.assertEqual(out.getvalue(), "{'a': [1, 2]}\n{'b': 1, 'a': 2}\n")

    def test_errors(self):
        for options in ({"indent": -1}, {"depth": 0}, {"width": 0}):
            with self.assertRaises(ValueError):
                pprint.pformat([], **options)


if __name__ == "__main__":
    unittest.main()
