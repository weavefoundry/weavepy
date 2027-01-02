"""Instances of subclasses of str, int, float, and bytes as arguments: functions
take them for the values in them, as they take members of an enumeration."""

import array
import ast
import base64
import binascii
import bisect
import calendar
import codecs
import collections
import colorsys
import csv
import datetime
import decimal
import difflib
import enum
import errno
import fnmatch
import fractions
import functools
import glob
import hashlib
import heapq
import hmac
import html
import importlib
import io
import ipaddress
import itertools
import json
import keyword
import marshal
import math
import ntpath
import operator
import signal
import os
import pathlib
import pickle
import queue
import random
import re
import select
import shlex
import socket
import stat
import statistics
import string
import struct
import textwrap
import threading
import time
import tokenize
import types
import unicodedata
import unittest
import urllib.parse
import uuid


class S(str):
    pass


class I(int):
    pass


class F(float):
    pass


class B(bytes):
    pass


class T(tuple):
    pass


class L(list):
    pass


class D(dict):
    pass


SUBCLASSES = {"S": S, "I": I, "F": F, "B": B, "T": T, "L": L, "D": D}
PLAIN = {"S": str, "I": int, "F": float, "B": bytes, "T": tuple, "L": list, "D": dict}

# Each is evaluated with the names above as the subclasses, and as the types.
CASES = r"""
int(S("5"))
int(S("ff"), I(16))
int(B(b"7"))
int(F(3.7))
int(I(4))
float(S("2.5"))
float(B(b"1.5"))
float(I(3))
float(F(1.5))
complex(S("1+2j"))
complex(I(1), F(2))
bool(I(0))
bool(S(""))
str(B(b"ab"), S("ascii"))
str(S("q"))
bytes(S("ab"), S("ascii"))
bytes(I(3))
bytes(B(b"xx"))
bytearray(I(2))
bytearray(S("a"), "ascii")
bytes([I(1), I(2)])
bytearray(b"abc").index(I(98))
b"abc".find(I(98))
b"abc".count(B(b"b"))
format(5, S(">5"))
format(F(1.25), S(".1f"))
format(I(5), "03d")
format(S("ab"), S(">4"))
"{:{}}".format(5, I(4))
"%s" % S("a")
"%d" % I(5)
"%5.2f" % F(1.234)
"%*d" % (I(5), 3)
"%c" % I(97)
"%c" % S("z")
"%x" % I(255)
S("%d-%s") % (1, S("k"))
b"%s" % B(b"a")
b"%d" % I(4)
"%(a)s" % D(a=1)
"%s %s" % T((1, 2))
f"{I(5):>{I(4)}}"
"%r" % F(1.5)
"abc"[I(1)]
"abc"[I(0):I(2)]
[1,2,3][I(1)]
[1,2,3][I(0):I(2)]
(1,2,3)[I(-1)]
b"abc"[I(1)]
range(10)[I(3)]
[0] * I(3)
"ab" * I(2)
I(2) * "ab"
(1,) * I(2)
b"a" * I(2)
[1,2,3].pop(I(0))
[1,2].insert(I(0), 5)
list(range(I(3)))
list(range(I(0), I(6), I(2)))
slice(I(1), I(3)).indices(I(5))
{1: 2}[I(1)]
{S("a"): 1}["a"]
{"a": 1}[S("a")]
{1.5: 1}[F(1.5)]
L([1,2])[I(0)]
memoryview(b"abc")[I(1)]
array.array(S("i"), [I(1)])
array.array("d", [F(1.5), I(2)])
"a b".split(S(" "))
"a b".split(None, I(1))
"abc".center(I(7), S("*"))
"abc".ljust(I(5))
"abc".zfill(I(5))
"a\tb".expandtabs(I(4))
"abc".replace(S("b"), S("x"), I(1))
"abc".find(S("c"), I(1))
"abc".strip(S("a"))
S(",").join([S("a"), "b"])
",".join(T(("a", "b")))
"ab".partition(S("b"))
"abc".removeprefix(S("a"))
"abc".count(S("b"))
"abc".encode(S("utf-8"), S("strict"))
b"abc".decode(S("utf-8"))
"abc".translate({I(97): S("z")})
"abc".translate(D({98: I(65)}))
S("abc").upper()
S("abc").title()
S("a,b").split(",")
S("abc")[1:]
S("a") + "b"
"a" + S("b")
S("ab") * 2
S("abc").casefold()
S(" a ").strip()
S("x").join("ab")
list(S("ab"))
len(S("ab"))
S("ab").isalpha()
sorted(S("ba"))
max(S("ab"))
S("abc").index("c")
S("5").isdigit()
I(5) + 1
1 + I(5)
I(5) / I(2)
I(5) // 2
I(5) % I(3)
I(2) ** I(3)
pow(I(2), I(5), I(7))
divmod(I(7), I(2))
-I(5)
~I(5)
abs(I(-5))
I(5) << I(1)
I(6) & I(3)
I(5) < F(5.5)
round(F(2.567), I(1))
round(I(1234), I(-2))
F(1.5) + I(1)
F(7.5) // I(2)
F(1.5) == 1.5
I(5).bit_length()
I(5).to_bytes(I(2), S("big"))
int.from_bytes(B(b"\x01\x02"), S("little"))
F(1.5).hex()
float.fromhex(S("0x1.8p0"))
F(2.0).is_integer()
chr(I(97))
ord(S("a"))
ord(B(b"a"))
hex(I(255))
oct(I(8))
bin(I(5))
sum([I(1), I(2)])
sum([F(1.5), I(2)], F(0.5))
max(I(1), I(3))
min(F(1.5), I(1))
sorted([I(3), 1, I(2)])
all([I(1)])
any([S("")])
isinstance(I(5), int)
eval(S("1+1"))
eval(B(b"1+2"))
eval(S("x"), D(x=5))
__import__(S("math")).__name__
importlib.import_module(S("json")).__name__
str(I(5))
str(T((1,)) )
ast.literal_eval(S("[1]"))
input.__name__
math.sqrt(I(4))
math.sqrt(F(4.0))
math.floor(F(2.5))
math.gcd(I(4), I(6))
math.factorial(I(5))
math.comb(I(5), I(2))
math.pow(I(2), F(3))
math.log(I(8), I(2))
math.isclose(F(1.0), 1)
math.ldexp(F(1.5), I(2))
math.hypot(I(3), I(4))
math.fsum([F(1.5), I(1)])
math.prod([I(2), F(1.5)])
math.copysign(I(1), F(-1))
math.isqrt(I(17))
math.trunc(F(2.5))
math.dist(T((0, 0)), L([3, 4]))
math.perm(I(4))
math.degrees(F(1.0))
math.frexp(F(8.0))
math.nextafter(F(1.0), I(2))
struct.pack(S("<iq"), I(1), I(2))
struct.pack("d", F(1.5))
struct.pack("5s", B(b"abc"))
struct.unpack(S("<h"), B(b"\x01\x00"))
struct.calcsize(S("ii"))
struct.unpack_from("b", B(b"abc"), I(1))
struct.Struct(S("i")).size
binascii.hexlify(B(b"ab"))
binascii.unhexlify(S("6162"))
binascii.crc32(B(b"a"), I(1))
base64.b64encode(B(b"ab"))
base64.b64decode(S("YWI="))
codecs.encode(S("ab"), S("rot13"))
codecs.decode(B(b"ab"), S("ascii"))
codecs.lookup(S("utf8")).name
b"a".hex(S(":"), I(1))
bytes.fromhex(S("61 62"))
B(b"ab").hex()
B(b"a,b").split(B(b","))
B(b"abc").replace(b"b", B(b"x"))
b"".join([B(b"a"), b"b"])
b"ab".startswith(B(b"a"))
b"ab".startswith((B(b"a"),))
b"ab".translate(None, B(b"a"))
marshal.loads(marshal.dumps(5))
pickle.loads(pickle.dumps([S("a"), I(1), F(1.5), B(b"q")]))
pickle.loads(B(pickle.dumps(1)))
re.compile(S("a+")).pattern
re.match(S("a+"), S("aab")).group()
re.sub(S("a"), S("b"), S("cac"))
re.sub("a", S("b"), "cac", count=I(1))
re.findall(S("."), S("ab"))
re.split(S(","), S("a,b"), maxsplit=I(1))
re.escape(S("a.b"))
re.match("(?P<n>a)", "a").group(S("n"))
re.match("(a)", "a").group(I(1))
re.match("(a)", "a")[I(1)]
re.search("b", S("abc"), I(2)).span()
re.compile("b").search(S("abc"), I(1), I(3)).span()
re.match(B(b"a"), B(b"ab")).group()
re.match("(a)", "a").expand(S(r"\1"))
json.dumps(S("a\xe9"))
json.dumps(I(5))
json.dumps(F(1.5))
json.dumps({S("a"): I(1), I(5): F(2.5), F(1.5): 1})
json.dumps(L([1]))
json.dumps(D(a=1))
json.dumps(T((1, 2)))
json.dumps([1], indent=I(2))
json.dumps([1], indent=S("  "))
json.dumps({"a": 1}, separators=(S(","), S(":")))
json.loads(S('{"a": 1}'))
json.loads(B(b"[1]"))
json.dumps({S("b"): 1, "a": 2}, sort_keys=True)
json.JSONEncoder().encode(S("x"))
json.JSONDecoder().raw_decode(S("1 x"))
json.dumps({I(1): 1}, indent=1)
time.strftime(S("%Y"), T((2020, 1, 1, 0, 0, 0, 0, 1, 0)))
time.gmtime(I(5)).tm_sec
time.gmtime(F(5.5)).tm_sec
time.strptime(S("2020"), S("%Y")).tm_year
datetime.date(I(2020), I(1), I(2))
datetime.datetime(I(2020), 1, 2, I(3))
datetime.datetime.strptime(S("2020-01-02"), S("%Y-%m-%d"))
datetime.date(2020,1,2).strftime(S("%d"))
datetime.timedelta(days=I(1), seconds=F(1.5))
datetime.timedelta(1) * I(2)
datetime.timedelta(1) * F(1.5)
datetime.timedelta(1) / F(2.0)
datetime.date.fromisoformat(S("2020-01-02"))
datetime.datetime.fromisoformat(S("2020-01-02T03:04:05"))
datetime.datetime.fromtimestamp(F(5.5), datetime.timezone.utc)
datetime.datetime.fromtimestamp(I(5), datetime.timezone.utc)
datetime.date.fromordinal(I(5))
datetime.datetime(2020,1,1).isoformat(S(" "), S("minutes"))
datetime.timezone(datetime.timedelta(0), S("X")).tzname(None)
format(datetime.date(2020,1,2), S("%Y"))
datetime.date(2020,1,2).replace(year=I(2021))
datetime.time(I(1), I(2)).hour
list(itertools.islice("abcd", I(1), I(3)))
list(itertools.repeat(1, I(2)))
list(itertools.islice(itertools.count(I(5), I(2)), 2))
list(itertools.combinations("abc", I(2)))
list(itertools.permutations("ab", I(1)))
list(itertools.product("ab", repeat=I(1)))
[list(x) for x in itertools.tee("ab", I(2))]
list(itertools.batched("abc", I(2)))
list(itertools.zip_longest("a", "bc", fillvalue=S("z")))
list(itertools.accumulate([I(1), I(2)]))
collections.deque("abc", I(2))
collections.deque("abc")[I(1)]
(lambda d: (d.rotate(I(1)), d)[1])(collections.deque("abc"))
collections.Counter(S("aab")).most_common(I(1))
collections.namedtuple(S("P"), S("x y"))(1, 2)
collections.namedtuple("P", [S("x")])(1)
collections.OrderedDict([(S("a"), 1)])
collections.defaultdict(int, D(a=1))
collections.ChainMap(D(a=1))[S("a")]
functools.reduce(operator.add, [I(1), I(2)])
operator.itemgetter(I(1))("abc")
operator.itemgetter(S("a"))({"a": 1})
operator.methodcaller(S("upper"))("a")
operator.index(I(5))
operator.length_hint([1], I(2))
operator.concat(S("a"), "b")
operator.mul(I(2), "a")
bisect.bisect([1, 2, 3], I(2))
bisect.bisect_left([1, 2, 3], 2, I(0), I(3))
heapq.nlargest(I(2), [3, 1, 2])
heapq.nsmallest(I(1), [I(3), I(1)])
decimal.Decimal(S("1.5"))
decimal.Decimal(I(5))
decimal.Decimal(F(1.5))
decimal.Decimal("1.234").quantize(decimal.Decimal(S("0.1")), S("ROUND_UP"))
decimal.Decimal(2) + I(1)
decimal.Decimal(2) ** I(2)
decimal.Decimal(2) == F(2.0)
round(decimal.Decimal("1.25"), I(1))
format(decimal.Decimal("1.5"), S(".2f"))
fractions.Fraction(S("1/3"))
fractions.Fraction(I(1), I(3))
fractions.Fraction(F(0.5))
fractions.Fraction(1, 3) + I(1)
decimal.Decimal(T((0, (1, 2), -1)))
statistics.mean([I(1), F(2.0)])
random.Random(S("a")).random()
random.Random(I(5)).randint(I(1), I(9))
random.Random(1).choice(S("abc"))
random.Random(1).sample(L([1, 2, 3]), I(2))
random.Random(1).getrandbits(I(8))
random.Random(F(1.5)).random()
random.Random(B(b"a")).random()
os.path.join(S("a"), S("b"))
os.path.basename(S("a/b"))
os.path.splitext(S("a.b"))
os.fsencode(S("a"))
os.fsdecode(B(b"a"))
os.path.normpath(S("a//b/.."))
os.path.split(S("a/b"))
os.path.commonprefix([S("ab"), "ac"])
pathlib.PurePosixPath(S("a"), S("b"))
pathlib.PurePosixPath("a") / S("b")
pathlib.PurePosixPath("a.b").with_suffix(S(".c"))
pathlib.PurePosixPath(S("a/b")).parts
fnmatch.fnmatch(S("ab"), S("a*"))
glob.escape(S("a*"))
ntpath.join(S("a"), S("b"))
io.StringIO(S("abc")).read(I(2))
io.BytesIO(B(b"abc")).read(I(2))
io.StringIO().write(S("ab"))
io.BytesIO().write(B(b"ab"))
io.StringIO("abc").seek(I(1))
io.BytesIO(b"abc").seek(I(-1), I(2))
io.StringIO("a\nb").readline(I(1))
list(io.StringIO(S("a\nb")))
io.TextIOWrapper(io.BytesIO(b"ab"), encoding=S("ascii")).read()
io.StringIO("a\r\nb", newline=S("\n")).read()
io.BytesIO(b"a\nb").readlines(I(1))
io.StringIO("ab").truncate(I(1))
io.BufferedReader(io.BytesIO(b"abc"), I(16)).peek(I(2))
textwrap.wrap(S("a b c"), I(3))
textwrap.dedent(S("  a"))
textwrap.indent(S("a"), S("  "))
string.Template(S("$a")).substitute(a=S("b"))
string.capwords(S("a b"))
unicodedata.name(S("a"))
unicodedata.normalize(S("NFC"), S("e\u0301"))
unicodedata.lookup(S("SPACE"))
unicodedata.category(S("a"))
html.escape(S("<"))
html.unescape(S("&lt;"))
urllib.parse.quote(S("a b"))
urllib.parse.urlsplit(S("http://a/b?c")).netloc
urllib.parse.urlencode({S("a"): I(1)})
urllib.parse.urljoin(S("http://a/b"), S("c"))
urllib.parse.parse_qs(S("a=1"))
shlex.split(S("a 'b c'"))
shlex.quote(S("a b"))
list(csv.reader([S("a,b")]))
list(csv.reader(["a;b"], delimiter=S(";")))
(lambda f: (csv.writer(f).writerow([S("a"), I(1), F(1.5)]), f.getvalue())[1])(io.StringIO())
keyword.iskeyword(S("if"))
uuid.UUID(S("12345678123456781234567812345678")).hex
uuid.UUID(int=I(5)).int
ipaddress.ip_address(S("1.2.3.4"))
ipaddress.ip_address(I(5))
ipaddress.ip_network(S("1.2.3.0/24")).num_addresses
calendar.monthrange(I(2020), I(2))
difflib.get_close_matches(S("ab"), [S("abc")])
tokenize.generate_tokens(io.StringIO(S("a")).readline).__next__().string
colorsys.rgb_to_hsv(F(0.5), I(0), I(0))
stat.filemode(I(0o644))
errno.errorcode[I(2)]
threading.Semaphore(I(1)).acquire()
queue.Queue(I(1)).maxsize
types.SimpleNamespace(**D(a=1))
contextvars.ContextVar(S("v")).name
socket.htons(I(5))
"""


def told(source, names):
    try:
        return re.sub("0x[0-9a-f]+", "0x", repr(eval(source, {**globals(), **names})))
    except Exception as e:
        return "%s: %s" % (type(e).__name__, e)


class Arguments(unittest.TestCase):
    def test_as_the_values_in_them(self):
        for source in CASES.strip().splitlines():
            with self.subTest(source):
                self.assertEqual(told(source, SUBCLASSES), told(source, PLAIN))

    def test_members_of_enumerations(self):
        class Word(enum.StrEnum):
            MODE = "r"
            FORMAT = "<i"
            CODE = "1 + 1"
            NAME = "json"

        class Number(enum.IntEnum):
            TWO = 2

        with open(os.devnull, Word.MODE) as f:
            self.assertEqual(f.read(), "")
        self.assertEqual(struct.pack(Word.FORMAT, Number.TWO), b"\2\0\0\0")
        self.assertEqual(eval(Word.CODE), 2)
        self.assertEqual(eval(compile(Word.CODE, "f", "eval")), 2)
        self.assertIs(importlib.import_module(Word.NAME), json)
        self.assertIs(__import__(Word.NAME), json)
        self.assertEqual([1, 2, 3].pop(Number.TWO), 3)
        self.assertEqual("a".ljust(Number.TWO, "."), "a.")
        self.assertEqual(type(Word.NAME, (), {}).__name__, "json")
        self.assertEqual(types.ModuleType(Word.NAME).__name__, "json")
        names = {}
        exec(Word.CODE.replace("1 + 1", "a = 5"), names)
        exec(S("b = 6"), names)
        self.assertEqual((names["a"], names["b"]), (5, 6))

    def test_print(self):
        f = io.StringIO()
        print("a", S("b"), sep=S("-"), end=S("|"), file=f)
        self.assertEqual(f.getvalue(), "a-b|")

    def test_the_system(self):
        time.sleep(F(0.0))
        self.assertEqual(select.select([], [], [], F(0.0)), ([], [], []))
        self.assertEqual(socket.inet_ntoa(B(socket.inet_aton(S("1.2.3.4")))), "1.2.3.4")
        self.assertEqual(hashlib.new(S("sha256"), B(b"x")).digest(), hashlib.sha256(b"x").digest())
        self.assertEqual(hmac.new(B(b"k"), B(b"m"), S("md5")).digest(), hmac.digest(b"k", b"m", "md5"))

    def test_a_program_s_own_errors_stand(self):
        calls = []

        def key(x):
            calls.append(x)
            raise TypeError("mine")

        for call in (
            lambda: min(S("ab"), key=key),
            lambda: functools.reduce(lambda a, b: key(b), S("ab")),
            lambda: re.sub(S("a"), key, S("cac")),
            lambda: "abc".translate(Table(key)),
        ):
            calls.clear()
            with self.assertRaisesRegex(TypeError, "^mine$"):
                call()
            self.assertEqual(len(calls), 1)

    def test_what_is_refused_all_the_same(self):
        for call, text in (
            (lambda: [1].pop(S("a")), "'S' object cannot be interpreted as an integer"),
            (lambda: "a".find(I(5)), "find() argument 1 must be str, not I"),
            (lambda: time.sleep(S("a")), None),
            (lambda: struct.pack(I(5)), None),
        ):
            with self.assertRaises(TypeError) as caught:
                call()
            if text:
                self.assertEqual(str(caught.exception), text)

    def test_objects_with_an_index(self):
        class At:
            def __init__(self, value):
                self.value = value

            def __index__(self):
                return self.value

        self.assertEqual([1, 2, 3].pop(At(0)), 1)
        self.assertEqual(L([1, 2, 3]).pop(At(-2)), 2)
        self.assertEqual(bytearray(b"abc").pop(At(0)), 97)
        self.assertEqual("a b c".split(None, At(1)), ["a", "b c"])
        self.assertEqual("a b c".rsplit(None, maxsplit=At(1)), ["a b", "c"])
        self.assertEqual("ab".center(At(4), "*"), "*ab*")
        self.assertEqual("ab".ljust(At(4)) + "ab".rjust(At(4)), "ab    ab")
        self.assertEqual("5".zfill(At(3)), "005")
        self.assertEqual(b"5".zfill(At(3)), b"005")
        self.assertEqual("a	b".expandtabs(At(4)), "a   b")
        self.assertEqual(binascii.crc32(b"a", At(1)), binascii.crc32(b"a", 1))
        self.assertEqual(b"abcd".hex(":", At(2)), "6162:6364")
        self.assertEqual(time.gmtime(At(5)).tm_sec, 5)
        self.assertEqual(operator.length_hint(iter([]), At(2)), 0)
        self.assertEqual(operator.length_hint(object(), At(2)), 2)
        self.assertEqual(os.strerror(At(2)), os.strerror(2))
        self.assertEqual(len(os.urandom(At(2))), 2)
        self.assertEqual(io.StringIO("abc").seek(At(1)), 1)
        self.assertEqual(io.BytesIO(b"abc").seek(At(-1), At(2)), 2)
        self.assertEqual(socket.htons(At(5)), socket.htons(5))
        self.assertEqual(re.sub("a", "b", "aa", count=At(1)), "ba")
        self.assertEqual(re.split(",", "a,b,c", maxsplit=At(1)), ["a", "b,c"])
        self.assertEqual(re.compile("b").search("abcb", At(2), At(4)).span(), (3, 4))
        with self.assertRaises(ZeroDivisionError):
            [1, 2].pop(Failing())
        with self.assertRaises(TypeError):
            [1, 2].pop(1.0)

    def test_what_a_class_says_of_itself(self):
        class Unhashable(str):
            __hash__ = None

        class Alone(int):
            def __add__(self, other):
                return NotImplemented

            __radd__ = __add__

        for call in (
            lambda: {"a": 1}.get(Unhashable("a")),
            lambda: {"a"}.discard(Unhashable("a")),
            lambda: dict.fromkeys([Unhashable("a")]),
            lambda: hash(Unhashable("a")),
            lambda: operator.add(Alone(1), Alone(2)),
            lambda: sum([Alone(1), Alone(2)], Alone(3)),
            lambda: "abc".translate({}, "a"),
        ):
            self.assertRaises(TypeError, call)

    def test_blocked(self):
        # A class that says that it can't do what its base can.
        class NoBytes(int):
            __bytes__ = None

        class NoIter(bytes):
            __iter__ = None

        class NoFormat(str):
            __format__ = None

        self.assertRaises(TypeError, bytes, NoBytes(3))
        self.assertRaises(TypeError, iter, NoIter(b"abc"))
        self.assertRaises(TypeError, list, NoIter(b"abc"))
        self.assertRaises(TypeError, format, NoFormat("a"))
        self.assertEqual(bytes(I(3)), bytes(3))

    def test_wakeup_fd(self):
        for args in ((), (signal.SIGINT, False), (I(1), 2)):
            self.assertRaises(TypeError, signal.set_wakeup_fd, *args)

    def test_tables(self):
        class Every:
            def __getitem__(self, code):
                if code == 98:
                    raise LookupError
                if code == 99:
                    return None
                return S(chr(code).upper())

        self.assertEqual("abcd".translate(Every()), "AbD")
        self.assertEqual("ab".translate(collections.defaultdict(lambda: "x", {97: I(98)})), "bx")
        self.assertEqual("ab".translate(collections.ChainMap({97: "z"})), "zb")
        with self.assertRaises(TypeError):
            "abc".translate(5)


class Failing:
    def __index__(self):
        return 1 // 0


class Table:
    def __init__(self, key):
        self.key = key

    def __getitem__(self, code):
        return self.key(code)


if __name__ == "__main__":
    unittest.main()
