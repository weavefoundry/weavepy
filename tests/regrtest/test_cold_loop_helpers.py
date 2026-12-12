"""Stdlib functions whose rarely run loops moved into helpers.

`copy.copy`'s reconstruction, `inspect.unwrap`, `configparser`'s
`_unify_values`, `collections`' `_count_elements` fallback, and
`typing._eval_type` each kept a loop that most calls never run; the loops
now live in helper functions. Each case runs hot over both the common
shape and the one that runs the loop, and must agree with CPython.
"""

import collections
import configparser
import copy
import functools
import inspect
import typing
import unittest

N = 500


class Plain:
    def __init__(self, a):
        self.a = a


class Slotted:
    __slots__ = ("a", "b")

    def __init__(self, a, b):
        self.a = a
        self.b = b


class Both:
    __slots__ = ("s", "__dict__")


class MyList(list):
    def __init__(self, *args):
        super().__init__(*args)
        self.appended = 0

    def append(self, x):
        self.appended += 1
        super().append(x)


class MyDict(dict):
    def __setitem__(self, k, v):
        super().__setitem__(k, v * 10)


class WithState:
    def __init__(self):
        self.seen = None

    def __reduce__(self):
        return (WithState, (), {"k": 1})

    def __setstate__(self, state):
        self.seen = state


class ColdLoopHelpersTests(unittest.TestCase):
    def test_shallow_copy_shapes(self):
        b = Both()
        b.s = 5
        b.x = 6
        ml = MyList([1, 2, 3])
        md = MyDict()
        dict.__setitem__(md, "k", 2)

        def run():
            out = None
            for i in range(N):
                p = copy.copy(Plain([i]))
                s = copy.copy(Slotted(1, [2]))
                bb = copy.copy(b)
                l2 = copy.copy(ml)
                d2 = copy.copy(md)
                w = copy.copy(WithState())
                out = (p.a, (s.a, s.b), (bb.s, bb.x), list(l2), l2.appended,
                       dict(d2), w.seen)
            return out

        got = run()
        self.assertEqual(got[0], [N - 1])
        self.assertEqual(got[1:], ((1, [2]), (5, 6), [1, 2, 3], 3, {"k": 20}, {"k": 1}))
        p = Plain([1])
        self.assertIs(copy.copy(p).a, p.a)

    def test_deepcopy_unchanged(self):
        md = MyDict()
        dict.__setitem__(md, "k", [2])

        def run():
            out = None
            for i in range(N):
                out = copy.deepcopy((Plain([i]), Slotted(1, [2]), MyList([[3]]), md))
            return out

        p, s, l2, d2 = run()
        self.assertEqual((p.a, s.b, list(l2)), ([N - 1], [2], [[3]]))
        self.assertEqual(dict(d2), {"k": [2] * 10})

    def test_unwrap(self):
        def base(a, b=2):
            return a + b

        @functools.wraps(base)
        def w1(*args, **kw):
            return base(*args, **kw)

        @functools.wraps(w1)
        def w2(*args, **kw):
            return w1(*args, **kw)

        def run():
            out = None
            for i in range(N):
                out = (
                    inspect.unwrap(base) is base,
                    inspect.unwrap(w2) is base,
                    inspect.unwrap(w2, stop=lambda f: f is w1) is w1,
                    inspect.unwrap(w2, stop=lambda f: True) is w2,
                    inspect.unwrap(int) is int,
                    str(inspect.signature(w2)),
                )
            return out

        self.assertEqual(run(), (True, True, True, True, True, "(a, b=2)"))

        def loop():
            pass

        loop.__wrapped__ = loop
        with self.assertRaisesRegex(ValueError, "wrapper loop"):
            inspect.unwrap(loop)

    def test_configparser_vars(self):
        cp = configparser.ConfigParser()
        cp.read_string("[s]\na = 1\nb = %(c)s\nc = 3\n")

        def run():
            out = None
            for i in range(N):
                out = (
                    cp.get("s", "a"),
                    cp.get("s", "b"),
                    cp.get("s", "a", vars={"A": 7}),
                    cp.get("s", "b", vars={"c": None, "C": 9}),
                    cp["s"]["a"],
                )
            return out

        self.assertEqual(run(), ("1", "3", "7", "9", "1"))

    def test_counter_fallback(self):
        class Tally(dict):
            def __setitem__(self, k, v):
                super().__setitem__(k, v)

            def get(self, k, default=None):
                return super().get(k, default)

        def run():
            out = None
            for i in range(N):
                c = collections.Counter()
                c.update("abracadabra")
                t = Tally()
                collections._count_elements(t, "abca")
                out = (dict(c), dict(t))
            return out

        self.assertEqual(
            run(),
            ({"a": 5, "b": 2, "r": 2, "c": 1, "d": 1}, {"a": 2, "b": 1, "c": 1}),
        )

    def test_type_hints(self):
        class C:
            x: "int"
            y: typing.List["str"]

        def run():
            out = None
            for i in range(N):
                out = typing.get_type_hints(C)
            return out

        self.assertEqual(run(), {"x": int, "y": typing.List[str]})


if __name__ == "__main__":
    unittest.main()
