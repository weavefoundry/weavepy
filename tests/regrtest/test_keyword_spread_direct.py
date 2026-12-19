"""`f(*args, **kw)` and `f(x, **kw)` into compiled functions and classes.

A call that spreads a tuple and a dict into a plain function, a method bound
to one, or a plain class's `__init__` binds the parameters by name and runs
the callee directly from compiled code. Each case runs hot inside a
forwarding wrapper (the shape `dataclasses.replace` has) and must agree with
CPython: the binding of every parameter kind, errors that leave nothing
half-done, the caller's mapping untouched, replaced defaults, a callee that
raises, an `__init__` that returns a value, and operands released after the
call.
"""

import dataclasses
import gc
import unittest

N = 3000


def named(a, b=2, *, c=3):
    return a, b, c


def posonly(a, /, b=2, **kw):
    return a, b, kw


def star(*args, **kw):
    return args, kw


def mutate(**kw):
    kw["added"] = True
    return kw


def boom(**kw):
    raise ValueError(sorted(kw))


def fwd(f, *a, **k):
    return f(*a, **k)


def fwd_one(f, x, **k):
    return f(x, **k)


class Pt:
    def __init__(self, x, y=0, **extra):
        self.x = x
        self.y = y
        self.extra = extra


class Bad:
    def __init__(self, **kw):
        return 1


class M:
    def m(self, a, b=5, **kw):
        return type(self).__name__, a, b, kw


@dataclasses.dataclass
class D:
    x: int
    y: int = 0


def rebuild(obj, /, **changes):
    return obj.__class__(**changes)


class Tracked:
    released = 0

    def __del__(self):
        Tracked.released += 1


class KeywordSpreadDirectTests(unittest.TestCase):
    def test_functions(self):
        d = {"b": 7}

        def run():
            out = None
            for i in range(N):
                out = (
                    fwd(named, 1, **d),
                    fwd(named, 1, c=i),
                    fwd(named, a=1),
                    fwd_one(posonly, 0, **d),
                    fwd_one(posonly, 0, a=1),
                    fwd(star, 1, 2, **d),
                    fwd(star, **{"z": i}),
                    fwd(mutate, **d),
                    fwd_one(M().m, 4, **d),
                    fwd(M().m, 4, q=1),
                )
            return out

        self.assertEqual(
            run(),
            (
                (1, 7, 3),
                (1, 2, N - 1),
                (1, 2, 3),
                (0, 7, {}),
                (0, 2, {"a": 1}),
                ((1, 2), {"b": 7}),
                ((), {"z": N - 1}),
                {"b": 7, "added": True},
                ("M", 4, 7, {}),
                ("M", 4, 5, {"q": 1}),
            ),
        )
        self.assertEqual(d, {"b": 7})

    def test_fresh_kwargs_each_call(self):
        d = {"k": 1}

        def run():
            seen = []
            for i in range(N):
                seen.append(fwd(star, **d)[1])
            return seen

        seen = run()
        self.assertIsNot(seen[0], seen[1])
        self.assertIsNot(seen[0], d)

    def test_errors(self):
        def run():
            errs = []
            for i in range(N):
                for call in (
                    lambda: fwd(named, 1, a=2),
                    lambda: fwd(named, b=2),
                    lambda: fwd(named, 1, zz=2),
                    lambda: fwd(star, **{1: 2}),
                    lambda: fwd_one(posonly, 1, **{"b": 1, "q": 2, "a": 3}),
                    lambda: fwd(boom, k=1),
                    lambda: rebuild(Pt(1), x=1, self=2),
                ):
                    try:
                        call()
                    except (TypeError, ValueError) as e:
                        errs.append(type(e).__name__)
            return errs[-6:], len(errs)

        errs, n = run()
        # (`posonly`'s `a` is positional-only, so `a=3` goes to `**kw`.)
        self.assertEqual(n, 6 * N)
        self.assertEqual(
            errs,
            ["TypeError", "TypeError", "TypeError", "TypeError", "ValueError", "TypeError"],
        )

    def test_replaced_defaults(self):
        def f(a, b=1, **kw):
            return a, b

        def run(n):
            out = None
            for i in range(n):
                out = fwd(f, 0, **{"x": 1})
            return out

        self.assertEqual(run(N), (0, 1))
        f.__defaults__ = (9,)
        self.assertEqual(run(N), (0, 9))

    def test_classes(self):
        d = {"y": 3, "z": 4}

        def run():
            out = None
            for i in range(N):
                p = fwd(Pt, 1, **d)
                q = rebuild(p, x=i)
                r = dataclasses.replace(D(1, 2), y=i)
                out = (p.x, p.y, p.extra, q.x, q.y, q.extra, r)
            return out

        self.assertEqual(run(), (1, 3, {"z": 4}, N - 1, 0, {}, D(1, N - 1)))
        self.assertEqual(d, {"y": 3, "z": 4})

    def test_init_returning_value(self):
        def run():
            n = 0
            for i in range(N):
                try:
                    fwd(Bad, k=i)
                except TypeError:
                    n += 1
            return n

        self.assertEqual(run(), N)

    def test_operands_released_after_call(self):
        def take(**kw):
            return len(kw)

        def run():
            for i in range(N):
                fwd(take, t=Tracked())
            return Tracked.released

        gc.collect()
        Tracked.released = 0
        self.assertEqual(run(), N)

    def test_recursion(self):
        def down(n, **kw):
            if n == 0:
                return kw
            return fwd(down, n - 1, **kw)

        self.assertEqual(down(50, a=1), {"a": 1})
        with self.assertRaises(RecursionError):
            down(100000, a=1)


if __name__ == "__main__":
    unittest.main()
