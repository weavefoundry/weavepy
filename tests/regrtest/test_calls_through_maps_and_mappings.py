"""Calls that a hot loop makes through `map` or with `*args` and `**kwargs`,
for every kind of callee."""

import collections
import dataclasses
import functools
import gc
import sys
import unittest

N = 400
calls = []


def plain(a, b=2, c=3):
    calls.append(a)
    return (a, b, c)


def star(*args, **kw):
    calls.append(args)
    return args, kw


def named(a, **kw):
    calls.append(a)
    return a, kw


def kwonly(a, *, b=2, c=3):
    return (a, b, c)


class Holder:
    def __init__(self, tag="t"):
        self.tag = tag

    def method(self, a, b=2, c=3):
        return (self.tag, a, b, c)

    @classmethod
    def cmethod(cls, a, b=2, c=3):
        return (cls.__name__, a, b, c)

    def __call__(self, a, b=2, c=3):
        return (self.tag, a, b, c)


class Star:
    def __call__(self, *args, **kw):
        return args, kw


class Leaf:
    def __call__(self, a, b=2, c=3):
        return a


class Plain:
    def __init__(self, a, b=2, c=3):
        calls.append(a)
        self.v = (a, b, c)

    def __eq__(self, other):
        return type(self) is type(other) and self.v == other.v

    __hash__ = None


class Slotted:
    __slots__ = ("v",)

    def __init__(self, a, b=2, c=3):
        self.v = (a, b, c)

    __eq__ = Plain.__eq__
    __hash__ = None


class Sub(Plain):
    def __init__(self, a, b=2, c=3):
        super().__init__(a, b, c)


class Made(Plain):
    def __new__(cls, a, b=2, c=3):
        self = object.__new__(cls)
        self.made = a
        return self


class Meta(type):
    def __call__(cls, a, b=2, c=3):
        calls.append(a)
        return super().__call__(a, b, c)


class WithMeta(metaclass=Meta):
    def __init__(self, a, b, c):
        self.v = (a, b, c)

    __eq__ = Plain.__eq__
    __hash__ = None


@dataclasses.dataclass
class Data:
    a: int
    b: int = 2
    c: int = 3


Tuple = collections.namedtuple("Tuple", "a b c", defaults=(2, 3))
Error = type("Error", (Exception,), {"__eq__": lambda x, y: x.args == y.args,
                                     "__hash__": None})


def cached(f):
    return functools.lru_cache(None)(f)


holder = Holder()
CALLEES = {
    "plain": plain,
    "star": star,
    "named": named,
    "kwonly": kwonly,
    "method": holder.method,
    "cmethod": Holder.cmethod,
    "instance": Holder("i"),
    "star instance": Star(),
    "leaf instance": Leaf(),
    "class": Plain,
    "slotted": Slotted,
    "subclass": Sub,
    "made": Made,
    "metaclass": WithMeta,
    "data": Data,
    "tuple": Tuple,
    "partial": functools.partial(plain),
    "partial positional": functools.partial(plain, 9),
    "partial keyword": functools.partial(plain, c=7),
    "partial both": functools.partial(star, 9, c=7),
    "partial method": functools.partial(holder.method, 8),
    "partial instance": functools.partial(Holder("p"), c=5),
    "partial class": functools.partial(Plain, c=5),
    "nested partial": functools.partial(functools.partial(plain, c=5), b=6),
    "cached": cached(plain),
    "cached star": cached(lambda *args, **kw: (args, tuple(kw.items()))),
}


def outcome(f, args, kw):
    """What `f(*args, **kw)` does, by the simplest route."""
    try:
        return f(*args, **kw)
    except TypeError as e:
        return str(e)


def call_outcome(call, f, args):
    try:
        return call(f, *args)
    except TypeError as e:
        return str(e)


class Mapped(unittest.TestCase):
    def test_items(self):
        sources = {
            "range": lambda: range(5),
            "list": lambda: [0, 1, 2, 3, 4],
            "deque": lambda: collections.deque(range(5)),
            "zip": lambda: zip(range(5), "abcde"),
            "enumerate": lambda: enumerate("abcde"),
            "str": lambda: "abcde",
            "generator": lambda: (i for i in range(5)),
        }
        for name, f in CALLEES.items():
            for source, make in sources.items():
                want = [outcome(f, (x,), {}) for x in make()]
                with self.subTest(callee=name, source=source):
                    for _ in range(N // 4):
                        got = []
                        for r in map(f, make()):
                            got.append(r)
                        self.assertEqual(got, want)
        del calls[:]

    def test_order_and_laziness(self):
        def run(f):
            seen = []
            it = iter(range(6))
            for r in map(f, it):
                seen.append((r, calls[-1]))
                if len(seen) == 3:
                    break
            return seen, list(it)

        for f in (plain, Plain, functools.partial(plain), star):
            for _ in range(N):
                seen, rest = run(f)
                self.assertEqual(len(seen), 3)
                self.assertEqual(rest, [3, 4, 5])
                self.assertEqual(len(calls), 3)
                del calls[:]

    def test_a_constructor_that_stops(self):
        class Stops:
            def __init__(self, x):
                if x == 3:
                    raise StopIteration
                self.x = x
                calls.append(x)

        class StopsNew:
            def __new__(cls, x):
                if x == 3:
                    raise StopIteration
                self = object.__new__(cls)
                self.x = x
                return self

        def stops(a, x):
            if x == 3:
                raise StopIteration
            calls.append(x)
            self = Holder()
            self.x = x
            return self

        for f in (Stops, StopsNew, functools.partial(stops, 1)):
            for _ in range(N):
                got = []
                it = map(f, range(6))
                for v in it:
                    got.append(v.x)
                else:
                    got.append("end")
                self.assertEqual(got, [0, 1, 2, "end"])
                self.assertEqual([v.x for v in it], [4, 5])
        del calls[:]

    def test_a_constructor_that_fails(self):
        class Fails:
            def __init__(self, x):
                self.x = 10 // (3 - x)

        class Returns:
            def __init__(self, x):
                return x

        for _ in range(N):
            got = []
            tb = None
            try:
                for v in map(Fails, range(6)):
                    got.append(v.x)
            except ZeroDivisionError as e:
                tb = e.__traceback__
            self.assertEqual(got, [3, 5, 10])
            names = []
            while tb:
                names.append(tb.tb_frame.f_code.co_name)
                tb = tb.tb_next
            self.assertEqual(names[-1], "__init__")
            self.assertEqual(len(names), 2)
            with self.assertRaisesRegex(TypeError, "should return None"):
                for v in map(Returns, [1]):
                    self.fail()

    def test_caches_count(self):
        for f in (cached(plain), functools.lru_cache(4)(lambda x: [x])):
            f.cache_clear()
            for _ in range(N):
                got = []
                for r in map(f, (1, 2, 1, 2, "x")):
                    got.append(r)
                self.assertIs(got[0], got[2])
            info = f.cache_info()
            self.assertEqual(info.misses, 3)
            self.assertEqual(info.hits, 5 * N - 3)
            with self.assertRaises(TypeError):
                for r in map(f, [[]]):
                    pass
        del calls[:]

    def test_objects_are_let_go(self):
        order = []

        class Item:
            def __init__(self, i):
                self.i = i

            def __del__(self):
                order.append(self.i)

        for _ in range(N):
            for item in map(Item, range(3)):
                order.append("x%d" % item.i)
            del item
            self.assertEqual(order, ["x0", 0, "x1", 1, "x2", 2])
            del order[:]


class Spread(unittest.TestCase):
    shapes = [
        ((1,), {}),
        ((1,), {"b": 5}),
        ((1,), {"c": 6}),
        ((1,), {"c": 6, "b": 5}),
        ((1, 2), {"c": 6}),
        ((), {"a": 1, "c": 6}),
        ((1, 2, 3), {}),
        ((), {}),
        ((1,), {"a": 1}),
        ((1,), {"zz": 1}),
        ((1, 2, 3, 4), {}),
    ]

    def test_every_shape(self):
        def ex(f, args, kw):
            return f(*args, **kw)

        def tail(f, args, kw):
            return f(1, *args, **kw)

        for name, f in CALLEES.items():
            for args, kw in self.shapes:
                want = [outcome(f, args, kw), outcome(f, (1, *args), kw)]
                with self.subTest(callee=name, args=args, kw=kw):
                    before = (args, dict(kw))
                    for _ in range(N // 8):
                        got = []
                        for call in (ex, tail):
                            try:
                                got.append(call(f, args, kw))
                            except TypeError as e:
                                got.append(str(e))
                        self.assertEqual(got, want)
                    self.assertEqual((args, kw), before)
        del calls[:]

    def test_the_mapping_is_a_copy(self):
        def f(*args, **kw):
            kw["more"] = 1
            return kw

        class C:
            def __call__(self, **kw):
                kw["more"] = 1
                return kw

        own = {"x": 1}
        part = functools.partial(f, 1, y=2)
        c = C()
        for _ in range(N):
            self.assertEqual(part(**own), {"y": 2, "x": 1, "more": 1})
            self.assertEqual(list(part(**own)), ["y", "x", "more"])
            self.assertEqual(part(**{"y": 3}), {"y": 3, "more": 1})
            self.assertEqual(c(**own), {"x": 1, "more": 1})
        self.assertEqual(own, {"x": 1})
        self.assertEqual(part.keywords, {"y": 2})

    def test_callables_replaced(self):
        class C:
            def __call__(self, *args, **kw):
                return 1

        c = C()

        def run(n):
            t = 0
            for _ in range(n):
                t += c(*(1, 2), **{"k": 1})
            return t

        self.assertEqual(run(N), N)
        C.__call__ = lambda self, *args, **kw: 2
        self.assertEqual(run(N), 2 * N)
        c.__call__ = lambda *args, **kw: 3
        self.assertEqual(run(N), 2 * N)
        C.__call__ = staticmethod(lambda *args, **kw: len(args))
        self.assertEqual(run(N), 2 * N)
        del C.__call__
        self.assertRaises(TypeError, run, 1)

    def test_a_callable_that_dies(self):
        gone = []

        class C:
            def __call__(self, x, **kw):
                return kw["k"]

            def __del__(self):
                gone.append(1)

        for i in range(N):
            self.assertEqual(C()(*(1,), **{"k": i}), i)
            self.assertEqual(functools.partial(C(), 1)(**{"k": i}), i)
        gc.collect()
        self.assertEqual(len(gone), 2 * N)

    def test_frames(self):
        class C:
            def __call__(self, *args, **kw):
                f = sys._getframe()
                return f.f_code.co_name, f.f_back.f_code.co_name

        c = C()
        part = functools.partial(c, 1, k=2)

        def caller():
            return c(*(1,), **{"z": 1}), part(*(1,), **{"z": 1})

        for _ in range(N):
            self.assertEqual(caller(), (("__call__", "caller"),) * 2)


def keywords(a, *, b=2, c=3):
    return (a, b, c)


def keyword(*, b=2):
    return b


def required(a, *, b):
    return b


def constant(a, *, b=2, c=3):
    return a


class Keywords:
    def method(self, *, b=2):
        return b

    @staticmethod
    def static(a, *, b=2):
        return b

    def __init__(self, *, b=2):
        self.b = b


class KeywordOnly(unittest.TestCase):
    """No positional argument binds a keyword-only parameter, however small
    and however warm the function is."""

    def test_nested(self):
        k = Keywords()

        def outcome(f, *args):
            try:
                return f(*args)
            except TypeError:
                return "error"

        # Each calls the function with one argument for each parameter.
        fs = [
            lambda f: keywords(1, 2, 3),
            lambda f: keyword(1),
            lambda f: required(1, 2),
            lambda f: constant(1, 2, 3),
            lambda f: f(1, 2, 3),
            lambda f: k.method(1),
            lambda f: Keywords.static(1, 2),
            lambda f: Keywords(1),
        ]
        good = [
            lambda f: keywords(1),
            lambda f: keyword(),
            lambda f: required(1, b=2),
            lambda f: constant(1, b=2, c=3),
            lambda f: f(1),
            lambda f: k.method(),
            lambda f: Keywords.static(1),
            lambda f: Keywords().b,
        ]
        want = [(1, 2, 3), 2, 2, 1, (1, 2, 3), 2, 2, 2]

        def forward(f, g):
            return f(g)

        for _ in range(N * 4):
            self.assertEqual([forward(f, keywords) for f in good], want)
        for _ in range(N):
            for f in fs:
                self.assertEqual(outcome(f, keywords), "error")
                self.assertEqual(outcome(forward, f, keywords), "error")
                self.assertEqual(
                    [outcome(forward, f, g) for g in (keywords, keywords)],
                    ["error"] * 2)
            self.assertRaises(TypeError, list, map(keyword, [1]))
            self.assertRaises(TypeError, list, map(required, [1], [2]))

    def test_with_loops(self):
        def f(a, *, b=2):
            t = 0
            for i in range(a):
                t += b
            return t

        def good(n):
            t = 0
            for _ in range(n):
                t += f(60) + f(60, b=1)
            return t

        def bad(n):
            t = 0
            for _ in range(n):
                try:
                    f(60, 3)
                except TypeError:
                    t += 1
            return t

        for _ in range(4):
            self.assertEqual(good(N), 180 * N)
            self.assertEqual(bad(N), N)


class Sites(unittest.TestCase):
    """One call that sees every callee: the same function called plainly
    and by a `partial` that stores arguments of its own."""

    def check(self, call, *args):
        fs = list(CALLEES.values())
        fs.extend([functools.partial(plain, 8, 9), functools.partial(Data, 7),
                   functools.partial(kwonly, 1), functools.partial(kwonly, c=8),
                   functools.partial(Star(), 5), functools.partial(named, z=1)])
        for order in (fs, fs[::-1], fs[::2] + fs[1::2]):
            # Each function by itself, and beside each of the partials.
            for i in range(len(order)):
                pair = order[i], order[(i * 7 + 3) % len(order)], plain, Plain
                want = [call_outcome(call, f, args) for f in pair]
                for _ in range(N // 8):
                    self.assertEqual(
                        [call_outcome(call, f, args) for f in pair], want)
            want = [call_outcome(call, f, args) for f in order]
            for _ in range(N // 8):
                self.assertEqual(
                    [call_outcome(call, f, args) for f in order], want)

    def test_known_answers(self):
        def one(f):
            return f(1)

        def two(f):
            return f(1, 4)

        def key(f):
            return f(1, c=4)

        part = functools.partial(plain, 9)
        for _ in range(N):
            self.assertEqual(one(plain), (1, 2, 3))
            self.assertEqual(one(part), (9, 1, 3))
            self.assertEqual(two(part), (9, 1, 4))
            self.assertEqual(two(plain), (1, 4, 3))
            self.assertEqual(key(part), (9, 1, 4))
            self.assertEqual(key(plain), (1, 2, 4))
            self.assertEqual(one(functools.partial(plain, 8, 9)), (8, 9, 1))
            with self.assertRaises(TypeError):
                two(functools.partial(plain, 8, 9))
            with self.assertRaises(TypeError):
                one(functools.partial(plain, 7, 8, 9))
        del calls[:]

    def test_no_argument(self):
        def call(f):
            return f()

        self.check(call)
        del calls[:]

    def test_one(self):
        def call(f, x):
            return f(x)

        self.check(call, 1)
        del calls[:]

    def test_two(self):
        def call(f, x, y):
            return f(x, y)

        self.check(call, 1, 2)
        del calls[:]

    def test_three(self):
        def call(f, x, y, z):
            return f(x, y, z)

        self.check(call, 1, 2, 3)
        del calls[:]

    def test_keyword(self):
        def call(f, x, y):
            return f(x, b=y)

        self.check(call, 1, 2)
        del calls[:]

    def test_other_keyword(self):
        def call(f, x, y):
            return f(x, c=y)

        self.check(call, 1, 2)
        del calls[:]

    def test_spread(self):
        def call(f, x):
            return f(*x)

        self.check(call, (1,))
        del calls[:]

    def test_spread_two(self):
        def call(f, x, kw):
            return f(*x, **kw)

        self.check(call, (1, 2), {"c": 5})
        del calls[:]


class Sets(unittest.TestCase):
    def test_displays(self):
        h, g = Holder(), Holder()

        def run():
            a = {h.method, h.method, g.method}
            b = {plain, star, plain, len}
            c = {(1, "a"), (1, "a"), (2, b"b")}
            d = {Holder, Plain, Holder, int, 1.5, None, b"x"}
            return (
                len(a), len(b), len(c), len(d),
                h.method in {h.method, g.cmethod},
                g.method in {h.method, h.cmethod},
                (2, b"b") in c, Holder in d,
            )

        for _ in range(N):
            self.assertEqual(run(), (2, 3, 2, 6, True, False, True, True))

    def test_unhashable(self):
        def run(x):
            return {plain, x}

        for _ in range(N):
            self.assertEqual(len(run(1)), 2)
            self.assertRaises(TypeError, run, ([],))
            self.assertRaises(TypeError, run, [])


if __name__ == "__main__":
    unittest.main()
