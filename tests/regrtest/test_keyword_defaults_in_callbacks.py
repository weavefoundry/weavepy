"""Callbacks with keyword-only defaults, and partials with keywords.

`map`, `filter`, `sorted`, `max` and the other native loops evaluate a
small callback in place. A function with keyword-only parameters takes
their defaults there, and a `functools.partial` binds its stored
keywords by name. These tests pin what the full call does for every
shape the in-place one has to decline or get right: a required
keyword-only parameter, a keyword that collides with a positional, one
that names nothing, a positional-only parameter named by keyword,
replaced defaults, stored keywords changed between calls, subclasses,
and tracing.
"""

import bisect
import functools
import heapq
import itertools
import sys
import traceback
import unittest

ROUNDS = 300
R = list(range(8))


def shift(v, *, off=1):
    return v + off


def scaled(v, scale=2, *, off=1, neg=False):
    return -(v * scale + off) if neg else v * scale + off


def required(v, *, off):
    return v + off


def posonly(v, /, scale=2, *, off=0):
    return v * scale + off


def joined(a, b, *, sep="-"):
    return "%s%s%s" % (a, sep, b)


def collecting(v, *, off=1, **kw):
    return v + off + len(kw)


def looping(v, *, off=1):
    t = 0
    for _ in range(3):
        t += v + off
    return t


class K:
    def m(self, v, *, off=10):
        return v + off

    @staticmethod
    def s(v, *, off=20):
        return v + off

    @classmethod
    def c(cls, v, *, off=30):
        return v + off


def raised(f):
    try:
        f()
    except Exception as e:
        names = [x.name for x in traceback.extract_tb(e.__traceback__)]
        return type(e).__name__, str(e), names[1:]
    return None


class KeywordOnlyDefaults(unittest.TestCase):
    def test_native_loops_fill_the_defaults(self):
        k = K()
        for _ in range(ROUNDS):
            self.assertEqual(list(map(shift, R)), [1, 2, 3, 4, 5, 6, 7, 8])
            self.assertEqual(list(map(scaled, R)), [1, 3, 5, 7, 9, 11, 13, 15])
            self.assertEqual(list(map(posonly, R)), [0, 2, 4, 6, 8, 10, 12, 14])
            self.assertEqual(list(map(joined, R[:2], R[:2])), ["0-0", "1-1"])
            self.assertEqual(list(map(collecting, R[:3])), [1, 2, 3])
            self.assertEqual(list(map(looping, R[:3])), [3, 6, 9])
            self.assertEqual(list(map(k.m, R[:3])), [10, 11, 12])
            self.assertEqual(list(map(K.s, R[:3])), [20, 21, 22])
            self.assertEqual(list(map(K.c, R[:3])), [30, 31, 32])
            self.assertEqual(sorted(R, key=scaled), R)
            self.assertEqual(max(R, key=shift), 7)
            self.assertEqual(list(filter(shift, [-1, 0, 1])), [0, 1])
            self.assertEqual(functools.reduce(joined, "abcd"), "a-b-c-d")
            self.assertEqual(
                list(itertools.starmap(joined, [(1, 2), (3, 4)])), ["1-2", "3-4"]
            )
            self.assertEqual(bisect.bisect_left(R, 4, key=shift), 3)
            self.assertEqual(heapq.nlargest(2, R, key=scaled), [7, 6])

    def test_a_required_keyword_only_parameter(self):
        for _ in range(ROUNDS):
            self.assertEqual(
                raised(lambda: list(map(required, R))),
                (
                    "TypeError",
                    "required() missing 1 required keyword-only argument: 'off'",
                    ["<lambda>"],
                ),
            )

    def test_a_surplus_positional_never_binds_one(self):
        for _ in range(ROUNDS):
            self.assertEqual(
                raised(lambda: list(map(shift, R, R))),
                (
                    "TypeError",
                    "shift() takes 1 positional argument but 2 were given",
                    ["<lambda>"],
                ),
            )

    def test_replaced_defaults(self):
        def f(v, scale=2, *, off=1):
            return v * scale + off

        for _ in range(ROUNDS):
            self.assertEqual(list(map(f, R[:3])), [1, 3, 5])
        f.__kwdefaults__ = {"off": 7}
        for _ in range(ROUNDS):
            self.assertEqual(list(map(f, R[:3])), [7, 9, 11])
        f.__defaults__ = (5,)
        for _ in range(ROUNDS):
            self.assertEqual(list(map(f, R[:3])), [7, 12, 17])
        f.__kwdefaults__ = {"other": 1}
        kind, message, _ = raised(lambda: list(map(f, R)))
        self.assertEqual(kind, "TypeError")
        self.assertTrue(
            message.endswith(".f() missing 1 required keyword-only argument: 'off'")
        )
        f.__kwdefaults__ = None
        self.assertEqual(raised(lambda: list(map(f, R)))[0], "TypeError")
        f.__kwdefaults__ = {"off": 0}
        f.__defaults__ = None
        kind, message, _ = raised(lambda: sorted(R, key=functools.partial(f, off=3)))
        self.assertEqual(kind, "TypeError")
        self.assertTrue(
            message.endswith(".f() missing 1 required positional argument: 'scale'")
        )


class PartialsWithKeywords(unittest.TestCase):
    def test_stored_keywords_bind_by_name(self):
        k = K()
        p1 = functools.partial(scaled, scale=3)
        p2 = functools.partial(scaled, off=5, neg=True)
        p3 = functools.partial(scaled, 7)
        p4 = functools.partial(required, off=2)
        p5 = functools.partial(joined, sep="+")
        p6 = functools.partial(joined, "L", sep="/")
        p7 = functools.partial(collecting, extra=1)
        p8 = functools.partial(looping, off=2)
        p9 = functools.partial(functools.partial(scaled, off=9), scale=4)
        p10 = functools.partial(k.m, off=1)
        for _ in range(ROUNDS):
            self.assertEqual(list(map(p1, R[:4])), [1, 4, 7, 10])
            self.assertEqual(sorted(R[:4], key=p2), [3, 2, 1, 0])
            self.assertEqual(max(R, key=p2), 0)
            self.assertEqual(list(map(p3, R[:3])), [1, 8, 15])
            self.assertEqual(list(map(p4, R[:3])), [2, 3, 4])
            self.assertEqual(list(map(p5, R[:2], R[:2])), ["0+0", "1+1"])
            self.assertEqual(functools.reduce(p5, "abc"), "a+b+c")
            self.assertEqual(list(map(p6, R[:2])), ["L/0", "L/1"])
            self.assertEqual(list(map(p7, R[:3])), [2, 3, 4])
            self.assertEqual(list(map(p8, R[:3])), [6, 9, 12])
            self.assertEqual(list(map(p9, R[:3])), [9, 13, 17])
            self.assertEqual(list(map(p10, R[:3])), [1, 2, 3])
            self.assertEqual(
                list(filter(functools.partial(scaled, scale=0, off=0), R)), []
            )
            self.assertEqual(
                [(key, len(list(g))) for key, g in itertools.groupby(R, key=p2)][:2],
                [(-5, 1), (-7, 1)],
            )

    def test_keywords_the_call_cannot_bind(self):
        collides = functools.partial(scaled, v=7)
        unknown = functools.partial(scaled, nope=1)
        named_posonly = functools.partial(posonly, v=3)
        surplus = functools.partial(scaled, 1, 2)
        for _ in range(ROUNDS):
            for loop in (
                lambda p: list(map(p, R)),
                lambda p: sorted(R, key=p),
                lambda p: max(R, key=p),
                lambda p: p(3),
            ):
                self.assertEqual(
                    raised(lambda: loop(collides))[:2],
                    ("TypeError", "scaled() got multiple values for argument 'v'"),
                )
                self.assertEqual(
                    raised(lambda: loop(unknown))[:2],
                    ("TypeError", "scaled() got an unexpected keyword argument 'nope'"),
                )
                self.assertEqual(
                    raised(lambda: loop(named_posonly))[:2],
                    (
                        "TypeError",
                        "posonly() got some positional-only arguments passed as "
                        "keyword arguments: 'v'",
                    ),
                )
                self.assertEqual(
                    raised(lambda: loop(surplus))[:2],
                    (
                        "TypeError",
                        "scaled() takes from 1 to 2 positional arguments but 3 "
                        "were given",
                    ),
                )

    def test_stored_keywords_changed_between_calls(self):
        q = functools.partial(scaled, scale=3)
        for _ in range(ROUNDS):
            self.assertEqual(list(map(q, R[:3])), [1, 4, 7])
        q.keywords["scale"] = 10
        for _ in range(ROUNDS):
            self.assertEqual(list(map(q, R[:3])), [1, 11, 21])
        q.keywords["off"] = 100
        self.assertEqual(sorted(R[:3], key=q), [0, 1, 2])
        self.assertEqual(list(map(q, R[:3])), [100, 110, 120])
        del q.keywords["scale"]
        self.assertEqual(list(map(q, R[:3])), [100, 102, 104])
        q.keywords["nope"] = 1
        self.assertEqual(raised(lambda: list(map(q, R)))[0], "TypeError")

    def test_subclasses(self):
        class P(functools.partial):
            pass

        class Q(functools.partial):
            def __call__(self, *a, **k):
                return "mine"

        sp = P(scaled, scale=6)
        sp.tag = "t"
        for _ in range(ROUNDS):
            self.assertEqual(list(map(sp, R[:3])), [1, 7, 13])
            self.assertEqual(sorted(R[:3], key=sp), [0, 1, 2])
            self.assertEqual(list(map(Q(scaled, scale=6), R[:2])), ["mine", "mine"])
        self.assertEqual(sp.tag, "t")


class Observed(unittest.TestCase):
    def test_tracing_sees_every_call(self):
        p = functools.partial(scaled, scale=3)
        for _ in range(ROUNDS):
            list(map(shift, R))
            list(map(p, R))
            sorted(R, key=p)
        events = []

        def tracer(frame, event, arg):
            if event == "call":
                events.append(frame.f_code.co_name)

        sys.settrace(tracer)
        try:
            list(map(shift, R[:3]))
            list(map(p, R[:3]))
            sorted(R[:3], key=functools.partial(scaled, off=2))
        finally:
            sys.settrace(None)
        self.assertEqual(events, ["shift"] * 3 + ["scaled"] * 6)

    def test_profiling_sees_every_call(self):
        p = functools.partial(scaled, off=2)
        for _ in range(ROUNDS):
            max(R, key=p)
        events = []

        def profiler(frame, event, arg):
            if event == "call":
                events.append(frame.f_code.co_name)

        sys.setprofile(profiler)
        try:
            list(map(shift, R[:2]))
            max(R[:2], key=p)
        finally:
            sys.setprofile(None)
        self.assertEqual(
            [e for e in events if e in ("shift", "scaled")], ["shift"] * 2 + ["scaled"] * 2
        )

    def test_recursion_through_a_partial(self):
        def deep(n, *, acc=0):
            if n <= 0:
                return acc
            return max([n - 1], key=functools.partial(deep, acc=acc + 1))

        def runaway(v, *, k=1):
            return list(map(runaway, [v]))

        for _ in range(20):
            self.assertEqual(deep(5), 4)
        self.assertRaises(RecursionError, runaway, 1)


if __name__ == "__main__":
    unittest.main()
