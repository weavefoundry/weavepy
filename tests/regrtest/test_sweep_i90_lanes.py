"""In-place lanes from the 2026-12-05 sweep, run hot against CPython.

`bisect`/`insort` of an exact list whose items compare natively run in
place (anything else takes the full call); `abs()` of a complex number;
`isinstance` with a tuple of classes on a generic alias (whose class is
found once per call); `csv.writer` sharing the default dialect;
`operator.methodcaller` with stored keywords calling a native method's
body directly; an `lru_cache` method called through an instance, the
wrapper loaded with the instance as its first argument; `attrgetter` of
a dotted name, its steps split once; and a class whose metaclass's
`__call__` is a Python function, called as that function from the start.
"""

import bisect
import csv
import enum
import functools
import io
import operator
import types
import typing
import unittest

N = 3000


class L(list):
    pass


class Rev:
    def __init__(self, v):
        self.v = v

    def __lt__(self, other):
        return self.v > other.v


class BisectLeafTests(unittest.TestCase):
    def test_searches(self):
        a = [1, 2, 2, 2, 5.5, 9]
        s = ["b", "d", "d", "f"]

        def run():
            out = None
            for i in range(N):
                out = (
                    bisect.bisect(a, 2),
                    bisect.bisect_left(a, 2),
                    bisect.bisect_right(a, 5.5),
                    bisect.bisect_left(a, 2.0),
                    bisect.bisect(s, "d"),
                    bisect.bisect_left(s, "a"),
                    bisect.bisect([], 3),
                    bisect.bisect(a, 2, 0, 2),
                    bisect.bisect(a, -4, lo=1),
                    bisect.bisect(a, 4, key=lambda v: v),
                    bisect.bisect(L(a), 2),
                )
            return out

        self.assertEqual(run(), (4, 1, 5, 1, 3, 0, 0, 2, 1, 4, 4))

    def test_insort(self):
        def run():
            out = None
            for i in range(N):
                r = [1, 5, 9]
                bisect.insort(r, 4)
                bisect.insort_left(r, 5)
                bisect.insort_right(r, 5.0)
                bisect.insort(r, 0)
                t = ["a", "c"]
                bisect.insort(t, "b")
                u = [Rev(3), Rev(1)]
                bisect.insort(u, Rev(2))
                lst = L([1, 3])
                bisect.insort(lst, 2)
                out = (r, t, [x.v for x in u], lst, type(lst).__name__)
            return out

        r, t, u, lst, name = run()
        self.assertEqual(r, [0, 1, 4, 5, 5, 5.0, 9])
        self.assertIs(type(r[4]), int)
        self.assertIs(type(r[5]), float)
        self.assertEqual((t, u, lst, name), (["a", "b", "c"], [3, 2, 1], [1, 2, 3], "L"))

    def test_errors(self):
        def run():
            errs = 0
            for i in range(N):
                try:
                    bisect.insort([1, 2], "x")
                except TypeError:
                    errs += 1
                try:
                    bisect.bisect(5, 1)
                except TypeError:
                    errs += 1
            return errs

        self.assertEqual(run(), 2 * N)


class AbsComplexTests(unittest.TestCase):
    def test_values(self):
        z = complex(3, 4)

        def run():
            out = None
            for i in range(N):
                out = (abs(z), abs(-z), abs(complex(0, -2)), abs(z * z + 1))
            return out

        self.assertEqual(run(), (5.0, 5.0, 2.0, abs(complex(-6, 24))))
        self.assertEqual(abs(complex(float("inf"), 1)), float("inf"))
        self.assertNotEqual(abs(complex(float("nan"), 1)), abs(complex(float("nan"), 1)))

    def test_overflow(self):
        big = complex(1.5e308, 1.5e308)

        def run():
            n = 0
            for i in range(N):
                try:
                    abs(big)
                except OverflowError:
                    n += 1
            return n

        self.assertEqual(run(), N)


class AliasIsinstanceTests(unittest.TestCase):
    def test_get_origin_and_args(self):
        def run():
            out = None
            for i in range(N):
                out = (
                    typing.get_origin(list[int]),
                    typing.get_args(dict[str, int]),
                    typing.get_origin(int | str),
                    typing.get_origin(int),
                    isinstance(list[int], (int, types.GenericAlias)),
                    isinstance(int | str, (types.GenericAlias, types.UnionType)),
                    isinstance(list[int], (int, str)),
                    type(list[int]) is types.GenericAlias,
                    type(types.SimpleNamespace(a=1)) is types.SimpleNamespace,
                    type(types.SimpleNamespace(**{f"k{j}": j for j in range(12)}))
                    is types.SimpleNamespace,
                )
            return out

        self.assertEqual(
            run(),
            (list, (str, int), types.UnionType, None, True, True, False, True, True, True),
        )


class CsvWriterDialectTests(unittest.TestCase):
    def test_rows(self):
        rows = [["a", "b c", 'q"t'], [1, 2.5, None]]

        def run():
            out = None
            for i in range(N):
                s = io.StringIO()
                w = csv.writer(s)
                w.writerows(rows)
                t = io.StringIO()
                csv.writer(t, delimiter=";", quoting=csv.QUOTE_ALL).writerow(rows[0])
                u = io.StringIO()
                csv.writer(u, "excel-tab").writerow(rows[0])
                out = (s.getvalue(), t.getvalue(), u.getvalue(), w.dialect.delimiter)
            return out

        self.assertEqual(
            run(),
            ('a,b c,"q""t"\r\n1,2.5,\r\n', '"a";"b c";"q""t"\r\n', 'a\tb c\t"q""t"\r\n', ","),
        )
        d = csv.writer(io.StringIO()).dialect
        self.assertEqual(
            (d.delimiter, d.quotechar, d.lineterminator, d.quoting, d.doublequote),
            (",", '"', "\r\n", csv.QUOTE_MINIMAL, True),
        )
        with self.assertRaises(AttributeError):
            d.delimiter = ";"


class S(str):
    def split(self, sep=None, maxsplit=-1):
        return ["sub", sep, maxsplit]


class Box:
    def pick(self, a, b=2, *, c=3):
        return (a, b, c)


class MethodcallerKeywordTests(unittest.TestCase):
    def test_values(self):
        split = operator.methodcaller("split", sep=",")
        rsplit = operator.methodcaller("rsplit", ",", maxsplit=1)
        lines = operator.methodcaller("splitlines", keepends=True)
        tabs = operator.methodcaller("expandtabs", tabsize=2)
        get = operator.methodcaller("get", "k", "dflt")
        pick = operator.methodcaller("pick", 1, c=9)
        sort = operator.methodcaller("sort", key=lambda v: -v)
        enc = operator.methodcaller("encode", "ascii", errors="replace")

        def run():
            out = None
            for i in range(N):
                lst = [1, 3, 2]
                sort(lst)
                out = (
                    split("a,b,,c"),
                    rsplit("a,b,c"),
                    lines("x\ny\n"),
                    tabs("a\tb"),
                    get({}),
                    get({"k": i}),
                    pick(Box()),
                    lst,
                    enc("h\xe9"),
                    split(S("q,r")),
                )
            return out

        self.assertEqual(
            run(),
            (
                ["a", "b", "", "c"],
                ["a,b", "c"],
                ["x\n", "y\n"],
                "a b",
                "dflt",
                N - 1,
                (1, 2, 9),
                [3, 2, 1],
                b"h?",
                ["sub", ",", -1],
            ),
        )

    def test_errors(self):
        bad = operator.methodcaller("split", nosuch=1)
        missing = operator.methodcaller("nosuch", sep=",")

        def run():
            errs = []
            for i in range(N):
                try:
                    bad("a,b")
                except TypeError as e:
                    errs.append(type(e))
                try:
                    missing("a,b")
                except AttributeError as e:
                    errs.append(type(e))
                try:
                    operator.methodcaller("split", sep=1)("a")
                except TypeError as e:
                    errs.append(type(e))
            return errs

        errs = run()
        self.assertEqual(len(errs), 3 * N)
        self.assertEqual(errs[-3:], [TypeError, AttributeError, TypeError])


class CachedMethodTests(unittest.TestCase):
    def test_hits_and_misses(self):
        calls = []

        class K:
            def __init__(self, tag):
                self.tag = tag

            @functools.lru_cache(maxsize=None)
            def f(self, a, b=0):
                calls.append((self.tag, a, b))
                return (self.tag, a + b)

        k1, k2 = K(1), K(2)

        def run():
            out = None
            for i in range(N):
                out = (k1.f(1), k2.f(1), k1.f(i % 3), k1.f(1, b=2), k2.f(a=4))
            return out

        self.assertEqual(run(), ((1, 1), (2, 1), (1, (N - 1) % 3), (1, 3), (2, 4)))
        self.assertEqual(len(calls), len(set(calls)))
        self.assertEqual(len(calls), 6)
        self.assertEqual(K.f.cache_info().misses, 6)

    def test_shadowing_and_replacement(self):
        class K:
            @functools.lru_cache(maxsize=2)
            def f(self, a):
                return ("cached", a)

        def run(k):
            out = []
            for i in range(N):
                out.append(k.f(i % 4))
                if i == N // 2:
                    k.f = lambda a: ("own", a)
                if i == 3 * N // 4:
                    K.f = lambda self, a: ("plain", a)
            return out

        k = K()
        out = run(k)
        self.assertEqual(out[0], ("cached", 0))
        self.assertEqual(out[N // 2 + 1], ("own", (N // 2 + 1) % 4))
        self.assertEqual(out[-1], ("own", (N - 1) % 4))
        del k.f
        self.assertEqual(k.f(7), ("plain", 7))

    def test_unhashable_and_custom_hash(self):
        class H:
            def __init__(self, v):
                self.v = v

            def __hash__(self):
                return 7

            def __eq__(self, other):
                return isinstance(other, H) and self.v == other.v

            @functools.lru_cache(maxsize=None)
            def f(self, a):
                return (self.v, a)

        class U:
            __hash__ = None

            @functools.lru_cache(maxsize=None)
            def f(self, a):
                return a

        def run():
            errs = 0
            out = None
            for i in range(N):
                out = (H(1).f(2), H(2).f(2))
                try:
                    U().f(1)
                except TypeError:
                    errs += 1
            return out, errs

        self.assertEqual(run(), (((1, 2), (2, 2)), N))
        self.assertEqual(H.f.cache_info().currsize, 2)


class Node:
    def __init__(self, **kw):
        self.__dict__.update(kw)

    @property
    def twice(self):
        return Node(v=self.v * 2)


class DottedAttrgetterTests(unittest.TestCase):
    def test_values(self):
        o = Node(a=Node(b=Node(c=1), v=4), v=3)
        g1 = operator.attrgetter("a.b.c")
        g2 = operator.attrgetter("a.v", "a.twice.v", "v")
        names = [f"a.k{j}" for j in range(12)]
        for j in range(12):
            setattr(o.a, f"k{j}", j)
        many = [operator.attrgetter(n) for n in names]

        def run():
            out = None
            for i in range(N):
                out = (g1(o), g2(o), [g(o) for g in many], operator.attrgetter("a." + "v")(o))
            return out

        self.assertEqual(run(), (1, (4, 8, 3), list(range(12)), 4))

    def test_errors_and_changes(self):
        o = Node(a=Node(b=2))
        g = operator.attrgetter("a.b")

        def run():
            out = []
            for i in range(N):
                if i == N // 2:
                    o.a = Node(b=5)
                try:
                    out.append(g(o) if i % 7 else g(Node(a=Node())))
                except AttributeError as e:
                    out.append(e.name)
            return out

        out = run()
        self.assertEqual(out[0], "b")
        self.assertEqual(out[1], 2)
        self.assertEqual(out[-1], 5 if (N - 1) % 7 else "b")
        self.assertEqual(out.count("b"), len(range(0, N, 7)))


class MetaclassCallTests(unittest.TestCase):
    def test_forwarding_and_replacement(self):
        seen = []

        class Meta(type):
            def __call__(cls, *a, **k):
                seen.append(cls.__name__)
                return super().__call__(*a, **k)

        class A(metaclass=Meta):
            def __init__(self, x, y=0):
                self.x = x + y

        class B(A):
            pass

        def run():
            out = None
            for i in range(N):
                if i == N // 2:
                    Meta.__call__ = lambda cls, *a, **k: ("replaced", a, k)
                out = (A(1), B(2, y=3))
            return out

        a, b = run()
        self.assertEqual(seen[:2], ["A", "B"])
        self.assertEqual(len(seen), 2 * (N // 2))
        self.assertEqual((a, b), (("replaced", (1,), {}), ("replaced", (2,), {"y": 3})))
        del Meta.__call__
        self.assertEqual(A(4).x, 4)

    def test_singleton_and_errors(self):
        class Single(type):
            _inst = {}

            def __call__(cls, *a):
                if cls not in cls._inst:
                    cls._inst[cls] = super().__call__(*a)
                return cls._inst[cls]

        class S(metaclass=Single):
            def __init__(self, v):
                self.v = v

        class Bad(type):
            def __call__(cls, x):
                raise ValueError(x)

        class X(metaclass=Bad):
            pass

        def run():
            errs = 0
            out = None
            for i in range(N):
                out = S(i).v
                try:
                    X(i)
                except ValueError:
                    errs += 1
                try:
                    X()
                except TypeError:
                    errs += 1
            return out, errs

        self.assertEqual(run(), (0, 2 * N))

    def test_enum_calls(self):
        class Color(enum.Enum):
            RED = 1
            GREEN = 2

        def run():
            out = None
            errs = 0
            for i in range(N):
                out = (Color(1), Color(2), Color(Color.RED), Color["GREEN"])
                try:
                    Color(9)
                except ValueError:
                    errs += 1
            return out, errs

        self.assertEqual(run(), ((Color.RED, Color.GREEN, Color.RED, Color.GREEN), N))


if __name__ == "__main__":
    unittest.main()
