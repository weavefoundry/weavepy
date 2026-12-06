"""In-place lanes from the second 2026-12-05 sweep, run hot against CPython.

An `int` or `bool` stored in a float array (`array("d").append(3)`) is
converted natively, as the setter's `float()` would convert it, and a
`bool` stored in an integer array is its int; `dict(enumerate(xs))` over
a list or tuple takes the counts as keys with no pair built; a
`str.format` field that is only a name (`{}`, `{0}`, `{name}`) of an
exact `str` or `int` is written straight in, and a `.attr` trailer on a
plain instance is read in place.
"""

import array
import unittest

N = 3000


class ArrayIntItemTests(unittest.TestCase):
    def test_float_arrays(self):
        def run():
            out = None
            for i in range(N):
                d = array.array("d")
                f = array.array("f")
                for j in range(4):
                    d.append(j)
                    f.append(j)
                d.append(True)
                f.append(False)
                d.append(2**54 + 2**30 + 1)
                f.append(2**54 + 2**30 + 1)
                d.append(10**20)
                d.extend([7, 8.5, False])
                d[0] = -3
                f[1] = True
                out = (d.tolist(), f.tolist())
            return out

        d, f = run()
        self.assertEqual(d, [-3.0, 1.0, 2.0, 3.0, 1.0, float(2**54 + 2**30), 1e20, 7.0, 8.5, 0.0])
        self.assertTrue(all(type(x) is float for x in d))
        self.assertEqual(f, [0.0, 1.0, 2.0, 3.0, 0.0, 2.0**54])

    def test_int_arrays(self):
        def run():
            out = None
            errs = 0
            for i in range(N):
                a = array.array("i")
                b = array.array("B")
                a.append(True)
                b.append(False)
                b.append(True)
                a.append(-5)
                try:
                    b.append(-1)
                except OverflowError:
                    errs += 1
                try:
                    a.append(1.5)
                except TypeError:
                    errs += 1
                out = (a.tolist(), b.tolist())
            return out, errs

        (a, b), errs = run()
        self.assertEqual((a, b, errs), ([1, -5], [0, 1], 2 * N))
        self.assertTrue(all(type(x) is int for x in a + b))

    def test_errors(self):
        def run():
            errs = []
            for i in range(N):
                d = array.array("d")
                try:
                    d.append("x")
                except TypeError as e:
                    errs.append(type(e))
                try:
                    d.append(10**400)
                except OverflowError as e:
                    errs.append(type(e))
            return errs

        errs = run()
        self.assertEqual(len(errs), 2 * N)
        self.assertEqual(errs[-2:], [TypeError, OverflowError])


class DictEnumerateTests(unittest.TestCase):
    def test_values(self):
        words = ["a", "b", "c", "a"]
        t = ("x", "y")

        def run():
            out = None
            for i in range(N):
                e = enumerate(words, 10)
                first = next(e)
                g = enumerate(c for c in "pq")
                out = (
                    dict(enumerate(words)),
                    dict(enumerate(t, -1)),
                    dict(enumerate([])),
                    first,
                    dict(e),
                    dict(e),
                    dict(g),
                    dict(enumerate(words, 2**63 - 2)),
                )
            return out

        self.assertEqual(
            run(),
            (
                {0: "a", 1: "b", 2: "c", 3: "a"},
                {-1: "x", 0: "y"},
                {},
                (10, "a"),
                {11: "b", 12: "c", 13: "a"},
                {},
                {0: "p", 1: "q"},
                {2**63 - 2: "a", 2**63 - 1: "b", 2**63: "c", 2**63 + 1: "a"},
            ),
        )

    def test_values_kept(self):
        items = [[1], [2]]

        def run():
            out = None
            for i in range(N):
                out = dict(enumerate(items))
            return out

        d = run()
        self.assertIs(d[0], items[0])
        self.assertIs(d[1], items[1])
        items.append([3])
        self.assertEqual(len(dict(enumerate(items))), 3)


class S(str):
    def __format__(self, spec):
        return "S!"


class I(int):
    def __format__(self, spec):
        return "I!"


class Pt:
    def __init__(self, x, y):
        self.x = x
        self.y = y

    @property
    def total(self):
        return self.x + self.y

    def __getattr__(self, name):
        if name == "dyn":
            return "D"
        raise AttributeError(name)


class FormatFieldTests(unittest.TestCase):
    def test_values(self):
        p = Pt(3, "q")

        def run():
            out = None
            for i in range(N):
                out = (
                    "{} {}".format(i, "a"),
                    "{0}-{1}-{0}".format("x", -7),
                    "{a}{b}{a}".format(a=1, b="z"),
                    "{}|{}|{}|{}".format(True, 2**70, 1.5, None),
                    "{} {}".format(S("s"), I(4)),
                    "{:{}}|{}".format(5, 3, "w"),
                    "{0.x}/{0.y}/{0.total}/{0.dyn}".format(Pt(1, 2)),
                    "{0.x}{0.y}".format(p),
                    "{p.x} {n}".format(p=p, n=i),
                    "{{}}{}{{x}}".format("in"),
                    "{_k}{K9}".format(_k=1, K9=2),
                )
            return out

        self.assertEqual(
            run(),
            (
                f"{N - 1} a",
                "x--7-x",
                "1z1",
                f"True|{2**70}|1.5|None",
                "S! I!",
                "  5|w",
                "1/2/3/D",
                "3q",
                f"3 {N - 1}",
                "{}in{x}",
                "12",
            ),
        )

    def test_errors(self):
        p = Pt(1, 2)

        def run():
            errs = []
            for i in range(N):
                for template, args, kw in (
                    ("{}{}", (1,), {}),
                    ("{0}{}", (1, 2), {}),
                    ("{}{0}", (1, 2), {}),
                    ("{a}", (), {"b": 1}),
                    ("{0.nope}", (p,), {}),
                    ("{5}", (1,), {}),
                ):
                    try:
                        template.format(*args, **kw)
                    except (IndexError, ValueError, KeyError, AttributeError) as e:
                        errs.append(type(e).__name__)
            return errs

        errs = run()
        self.assertEqual(len(errs), 6 * N)
        self.assertEqual(
            errs[-6:],
            ["IndexError", "ValueError", "ValueError", "KeyError", "AttributeError", "IndexError"],
        )


if __name__ == "__main__":
    unittest.main()
