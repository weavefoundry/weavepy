"""`f(**d)` into a function with `**kwargs`, in hot loops.

The dict the call merges is handed to the callee as its `**kwargs` when no
key names a parameter a keyword could bind; each case must agree with
CPython: the caller's mapping left untouched by the callee's changes, keys
that bind named parameters, positional-only names going to `**kwargs`,
non-string keys, duplicate keywords, `*args` alongside, bound methods,
defaults, and a dict the caller still holds.
"""

import unittest

N = 3000


def kw_only(**kw):
    return kw


def mutate(**kw):
    kw["added"] = 1
    kw.pop("a", None)
    return kw


def posonly(a, b=2, /, **kw):
    return a, b, kw


def named(a, b=2, **kw):
    return a, b, kw


def kwonly(*, c=3, **kw):
    return c, kw


def star(*args, **kw):
    return args, kw


class M:
    def m(self, **kw):
        return self.__class__.__name__, kw


class KwargsMergedTakeoverTests(unittest.TestCase):
    def test_shapes(self):
        d = {"a": 1, "b": 2}
        m = M()

        def run():
            out = None
            for i in range(N):
                out = (
                    kw_only(**d),
                    mutate(**d),
                    posonly(0, **d),
                    named(**d),
                    named(5, **{"c": i}),
                    kwonly(**d),
                    kwonly(**{"c": 9, "z": 1}),
                    star(1, 2, **d),
                    star(**{}),
                    m.m(**d),
                    kw_only(**d, e=5),
                    kw_only(**{"x": i}, **d),
                )
            return out

        got = run()
        self.assertEqual(
            got,
            (
                {"a": 1, "b": 2},
                {"b": 2, "added": 1},
                (0, 2, {"a": 1, "b": 2}),
                (1, 2, {}),
                (5, 2, {"c": N - 1}),
                (3, {"a": 1, "b": 2}),
                (9, {"z": 1}),
                ((1, 2), {"a": 1, "b": 2}),
                ((), {}),
                ("M", {"a": 1, "b": 2}),
                {"a": 1, "b": 2, "e": 5},
                {"x": N - 1, "a": 1, "b": 2},
            ),
        )
        self.assertEqual(d, {"a": 1, "b": 2})

    def test_fresh_dict_each_call(self):
        d = {"a": 1}

        def run():
            seen = []
            for i in range(N):
                k = kw_only(**d)
                seen.append(k)
            return seen

        seen = run()
        self.assertIsNot(seen[0], seen[1])
        self.assertIsNot(seen[0], d)
        seen[0]["z"] = 1
        self.assertEqual(seen[1], {"a": 1})
        self.assertEqual(d, {"a": 1})

    def test_errors(self):
        def run():
            errs = []
            for i in range(N):
                for call in (
                    lambda: kw_only(**{1: 2}),
                    lambda: named(1, **{"a": 2}),
                    lambda: kw_only(**{"a": 1}, a=2),
                    lambda: posonly(**{"a": 1}),
                ):
                    try:
                        call()
                    except TypeError as e:
                        errs.append(type(e).__name__)
            return errs[-4:], len(errs)

        self.assertEqual(run(), (["TypeError"] * 4, 4 * N))

    def test_str_subclass_keys(self):
        class S(str):
            pass

        def run():
            out = None
            for i in range(N):
                out = kw_only(**{S("k"): i})
            return out

        got = run()
        self.assertEqual(got, {"k": N - 1})


if __name__ == "__main__":
    unittest.main()
