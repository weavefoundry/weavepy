"""`f(*args)`, `f(**kw)` and forwarding wrappers in hot loops, for every kind
of callee, against the same call made once by fresh code."""

import collections
import enum
import functools
import gc
import operator
import sys
import unittest

N = 300


class Color(enum.Enum):
    RED = 1
    BLUE = 2


class Level(enum.IntEnum):
    LOW = 1
    HIGH = 2


Point = collections.namedtuple("Point", "x y", defaults=[7])


class Obj:
    a = 5

    def __init__(self, x=0, *rest, k=1, **kw):
        self.x = x
        self.rest = rest
        self.k = k
        self.kw = kw

    def __call__(self, *args, **kw):
        return ("call", self.x, args, kw)

    def meth(self, a, b=2, *, c=3):
        return (self.x, a, b, c)

    @classmethod
    def cm(cls, *a, **k):
        return (cls.__name__, a, k)

    @staticmethod
    def sm(a, b=4):
        return (a, b)

    def __eq__(self, other):
        return (self.x, self.rest, self.k, self.kw) == (
            other.x,
            other.rest,
            other.k,
            other.kw,
        )

    def __repr__(self):
        return "Obj(%r, %r, %r, %r)" % (self.x, self.rest, self.k, self.kw)


class Sub(Obj):
    def __call__(self, a, b=3):
        return ("sub", a, b)


class Meta(type):
    def __call__(cls, *a, **k):
        return (cls.__name__, a, k)


class Made(metaclass=Meta):
    pass


class New:
    def __new__(cls, *a, **k):
        return ("new", a, sorted(k))


class Slotted:
    __slots__ = ("v",)

    def __call__(self, *a):
        return ("slotted",) + a


def plain(a, b=2, *args, c=3, **kw):
    return (a, b, args, c, sorted(kw.items()))


def kwonly(*, a=1, b):
    return (a, b)


def posonly(a, b=2, /, c=3):
    return (a, b, c)


def gen(*a, **k):
    yield a
    yield sorted(k)


p = functools.partial
obj = Obj(9)

CALLEES = {
    "plain": plain,
    "kwonly": kwonly,
    "posonly": posonly,
    "lambda": lambda *a, **k: (a, k),
    "method": obj.meth,
    "classmethod": Obj.cm,
    "staticmethod": Obj.sm,
    "unbound": Obj.meth,
    "class": Obj,
    "sub": Sub(1),
    "instance": obj,
    "slotted": Slotted(),
    "metaclass": Made,
    "new": New,
    "namedtuple": Point,
    "enum": Color,
    "intenum": Level,
    "int": int,
    "str": str,
    "dict": dict,
    "list": list,
    "tuple": tuple,
    "type": type,
    "range": range,
    "slice": slice,
    "bytes": bytes,
    "float": float,
    "max": max,
    "sorted": sorted,
    "getattr": getattr,
    "isinstance": isinstance,
    "str.upper": str.upper,
    "str.join": str.join,
    "dict.get": dict.get,
    "bound upper": "abc".upper,
    "bound replace": "abcabc".replace,
    "bound format": "{0}-{k}".format,
    "itemgetter": operator.itemgetter(1),
    "itemgetter2": operator.itemgetter(1, 0),
    "attrgetter": operator.attrgetter("a"),
    "attrgetter2": operator.attrgetter("a", "x"),
    "methodcaller": operator.methodcaller("meth", 1, b=5),
    "partial": p(plain, 1),
    "partial kw": p(plain, b=8),
    "partial both": p(plain, 1, 2, 3, c=9, z=4),
    "partial max": p(max, 3),
    "partial int": p(int, base=16),
    "partial getter": p(operator.itemgetter(0)),
    "partial class": p(Obj, 1, k=5),
    "partial partial": p(p(plain, 1), 2, c=0),
    "partial instance": p(obj, 1, z=2),
    "gen": gen,
}

ARGS = [
    (),
    (1,),
    (2,),
    (1, 2),
    (1, 2, 3),
    ("abc",),
    ("ff",),
    ("b", "z"),
    (",", ["x", "y"]),
    ([3, 1, 2],),
    ([(1, 2), (3, 4)],),
    (obj,),
    (obj, 1),
    (obj, "a"),
    (obj, "nope", 3),
    ({"k": 1}, "k"),
    (1, int),
    (1, 2, 3, 4, 5),
]

KWARGS = [
    {},
    {"b": 5},
    {"c": 6},
    {"a": 1, "b": 2},
    {"k": 4},
    {"x": 1, "y": 2},
    {"key": None},
    {"reverse": True},
    {"base": 8},
    {"z": 1, "c": 2},
]


def settle(value):
    if isinstance(value, type(gen())):
        return list(value)
    return value


def outcome(call, f, args, kw):
    try:
        return ("ok", settle(call(f, args, kw)))
    except Exception as e:
        return (type(e), str(e))


def fresh(source):
    space = {}
    exec(source, space)
    return space["call"]


STAR = "def call(f, args, kw):\n    return f(*args)\n"
BOTH = "def call(f, args, kw):\n    return f(*args, **kw)\n"
WRAP = (
    "def call(f, args, kw):\n"
    "    def wrapper(*args, **kwargs):\n"
    "        return f(*args, **kwargs)\n"
    "    return wrapper(*args, **kw)\n"
)
WRAP_ONE = (
    "def call(f, args, kw):\n"
    "    def wrapper(*args):\n"
    "        return f(*args)\n"
    "    return wrapper(*args)\n"
)
METHOD = (
    "class W:\n"
    "    def __init__(self, f): self.f = f\n"
    "    def go(self, *args, **kwargs): return self.f(*args, **kwargs)\n"
    "def call(f, args, kw):\n"
    "    return W(f).go(*args, **kw)\n"
)


def same(a, b):
    if a == b and type(a[1]) is type(b[1]):
        return True
    return False


class ByKindTests(unittest.TestCase):
    def sweep(self, source, with_kw):
        for name, f in CALLEES.items():
            hot = fresh(source)
            warm = [a for a in ARGS if outcome(fresh(source), f, a, {})[0] == "ok"]
            for a in warm[:2]:
                for _ in range(N):
                    outcome(hot, f, a, {})
            for args in ARGS:
                for kw in KWARGS if with_kw else ({},):
                    cold = outcome(fresh(BOTH if with_kw else STAR), f, args, dict(kw))
                    for spread in (args, list(args)):
                        got = outcome(hot, f, spread, dict(kw))
                        if not same(got, cold):
                            self.fail("%s%r %r: %r is not %r" % (name, args, kw, got, cold))

    def test_star(self):
        self.sweep(STAR, False)

    def test_star_and_keywords(self):
        self.sweep(BOTH, True)

    def test_wrapper(self):
        self.sweep(WRAP, True)

    def test_wrapper_of_positionals(self):
        self.sweep(WRAP_ONE, False)

    def test_wrapper_method(self):
        self.sweep(METHOD, True)


def forward(f, *args, **kwargs):
    return f(*args, **kwargs)


class KeywordTests(unittest.TestCase):
    def test_partial_keyword_order_and_override(self):
        def f(**kw):
            return list(kw.items())

        q = p(f, b=1, a=2)
        for i in range(N):
            self.assertEqual(forward(q, c=i), [("b", 1), ("a", 2), ("c", i)])
            self.assertEqual(forward(q, a=i), [("b", 1), ("a", i)])
            self.assertEqual(forward(q), [("b", 1), ("a", 2)])
        self.assertEqual(q.keywords, {"b": 1, "a": 2})

    def test_kwargs_are_the_callees_own(self):
        def f(**kw):
            kw["added"] = 1
            return kw

        for make in (lambda: f, lambda: p(f), lambda: p(f, z=1)):
            g = make()
            mine = {"a": 1}
            for _ in range(N):
                got = forward(g, **mine)
                self.assertEqual(got["added"], 1)
            self.assertEqual(mine, {"a": 1})

        def outer(*args, **kwargs):
            r = f(*args, **kwargs)
            return r, kwargs

        for _ in range(N):
            got, own = outer(b=2)
            self.assertEqual(own, {"b": 2})
            self.assertEqual(got, {"b": 2, "added": 1})

    def test_callee_changes_kind(self):
        kinds = list(CALLEES.values())
        args = {"a": 1, "b": 2}
        for _ in range(40):
            for f in kinds:
                got = outcome(lambda f, a, k: forward(f, *a, **k), f, (1,), args)
                cold = outcome(fresh(BOTH), f, (1,), args)
                self.assertTrue(same(got, cold), (f, got, cold))

    def test_a_class_called_differently_later(self):
        class A:
            def __call__(self, x):
                return ("first", x)

        a = A()

        def call(args):
            return a(*args)

        for i in range(N):
            self.assertEqual(call((i,)), ("first", i))
        A.__call__ = lambda self, x: ("second", x)
        self.assertEqual(call((1,)), ("second", 1))
        A.__call__ = operator.itemgetter(0)
        self.assertEqual(call(("xy",)), "x")
        del A.__call__
        with self.assertRaises(TypeError):
            call((1,))


class Dies:
    log = []

    def __init__(self, tag):
        self.tag = tag

    def __del__(self):
        Dies.log.append(self.tag)


class LifetimeTests(unittest.TestCase):
    def test_arguments_die_after_the_call(self):
        def call(f, *args):
            return f(*args)

        f = operator.attrgetter("tag")
        str_ = str
        for i in range(N):
            Dies.log.clear()
            self.assertEqual(call(f, Dies(i)), i)
            gc.collect(0) if i % 50 == 0 else None
            self.assertEqual(Dies.log, [i])
            self.assertIn("Dies", call(str_, Dies(i)))
            self.assertEqual(Dies.log, [i, i])

    def test_counts_stay(self):
        if not hasattr(sys, "getrefcount"):
            self.skipTest("no reference counts")

        def call(f, *args, **kw):
            return f(*args, **kw)

        a, b = object(), object()
        fs = [
            p(lambda *a, **k: None, 1),
            operator.itemgetter(0),
            obj,
            Made,
            Point,
            Obj.cm,
        ]
        for f in fs:
            call(f, [a], b)if f is Point or f is obj or f is Made else call(f, [a])
        before = sys.getrefcount(a), sys.getrefcount(b)
        for _ in range(N):
            for f in fs:
                if f is Point or f is obj or f is Made:
                    call(f, a, b)
                else:
                    call(f, [a])
        self.assertEqual((sys.getrefcount(a), sys.getrefcount(b)), before)

    def test_raise_leaves_nothing_behind(self):
        def call(f, *args):
            return f(*args)

        f = operator.itemgetter(5)
        for i in range(N):
            Dies.log.clear()
            try:
                call(f, [Dies(i)])
            except IndexError:
                pass
            self.assertEqual(Dies.log, [i])


class Wraps:
    def __init__(self, xs):
        self.xs = xs

    def __iter__(self):
        return iter(self.xs)


class Gives:
    def __init__(self, xs):
        self.xs = xs

    def __iter__(self):
        yield from self.xs


class Steps:
    def __init__(self, n):
        self.n = n

    def __iter__(self):
        return self

    def __next__(self):
        if not self.n:
            raise StopIteration
        self.n -= 1
        return self.n


class Bad:
    def __iter__(self):
        raise KeyError("no")


class NotIter:
    def __iter__(self):
        return 5


class Items:
    def __getitem__(self, i):
        if i > 2:
            raise IndexError
        return i


class SpreadTests(unittest.TestCase):
    def test_every_kind_of_spread(self):
        def star(f, xs):
            return f(*xs)

        def both(f, xs, kw):
            return f(*xs, **kw)

        def f(*a, **k):
            return a

        makers = [
            lambda: Wraps([1, 2]),
            lambda: Wraps((1, 2)),
            lambda: Wraps({1: 2}),
            lambda: Gives([1, 2]),
            lambda: Steps(3),
            lambda: Items(),
            lambda: {1: 2, 3: 4},
            lambda: {1: 2}.items(),
            lambda: {5},
            lambda: frozenset([6]),
            lambda: "ab",
            lambda: range(3),
            lambda: iter([1, 2]),
            lambda: map(str, (1, 2)),
            lambda: zip("ab", "cd"),
            lambda: (x for x in (1, 2)),
            lambda: b"ab",
            lambda: collections.deque([1, 2]),
            lambda: Point(1, 2),
        ]
        for make in makers:
            want = tuple(make())
            for _ in range(N):
                self.assertEqual(star(f, make()), want)
                self.assertEqual(both(f, make(), {}), want)
                self.assertEqual(both(f, make(), {"k": 1}), want)
            self.assertEqual(star(list, [make()]), list(want))
            self.assertEqual(star(p(f, 0), make()), (0,) + want)

    def test_spread_that_fails(self):
        def star(f, xs):
            return f(*xs)

        def f(*a):
            return a

        for _ in range(N):
            self.assertEqual(star(f, Wraps([1])), (1,))
            with self.assertRaises(KeyError):
                star(f, Bad())
            with self.assertRaisesRegex(TypeError, "non-iterator"):
                star(f, NotIter())
            with self.assertRaisesRegex(TypeError, "must be an iterable, not int"):
                star(f, 5)

    def test_spread_calls_iter_once(self):
        log = []

        class L:
            def __iter__(self):
                log.append(1)
                return iter([1])

            def __len__(self):
                return 1

        def star(f, xs):
            return f(*xs)

        x = L()
        for i in range(N):
            self.assertEqual(star(lambda *a: a, x), (1,))
        self.assertEqual(len(log), N)


if __name__ == "__main__":
    unittest.main()
