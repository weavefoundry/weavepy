"""Cached-field property getters, bisect keyword calls, and strict zip drains.

A property whose getter is `try: return self._x` with a handler that fills
the field (pathlib's cached properties) answers from the field once it's
set, and runs the handler while it isn't. Keyword calls of the bisect
functions (`lo=`, `hi=`, `key=len`) settle without running code when they
can and keep CPython's errors when they can't. `list(zip(..., strict=True))`
takes every row at once when the sources have as many items left, and
raises CPython's error when they don't. A frameless evaluation never steps
an iterator it might then hand back to the ordinary call. A `groupby` group
under a builtin key drains whole, leaving the next group's first value held.
"""

import bisect
import itertools
import unittest


HOT = 300


class Path:
    __slots__ = ("raw", "_norm")

    def __init__(self, raw):
        self.raw = raw

    @property
    def norm(self):
        try:
            return self._norm
        except AttributeError:
            self._norm = self.raw.lower()
            return self._norm

    def __eq__(self, other):
        if not isinstance(other, Path):
            return NotImplemented
        return self.norm == other.norm and self.kind is other.kind

    def __hash__(self):
        return hash(self.norm)

    kind = "posix"


class WinPath(Path):
    __slots__ = ("extra",)
    kind = "windows"


class Plain:
    def __init__(self, v):
        self.v = v

    @property
    def cached(self):
        try:
            return self._cached
        except AttributeError:
            self._cached = self.v * 2
            return self._cached


class CachedGetterTests(unittest.TestCase):
    def test_equality_fills_then_reads(self):
        for i in range(HOT):
            a, b = Path("A/B%d" % (i % 3)), Path("a/b%d" % (i % 3))
            self.assertTrue(a == b)
            self.assertFalse(a == Path("x"))
            self.assertEqual(a.norm, "a/b%d" % (i % 3))

    def test_deleted_field_refills(self):
        p = Path("ABC")
        for i in range(HOT):
            self.assertEqual(p.norm, "abc")
            if i % 7 == 0:
                del p._norm
                p.raw = "ABC"

    def test_subclass_and_kind(self):
        for i in range(HOT):
            a, w = Path("q"), WinPath("q")
            self.assertEqual(w.norm, "q")
            self.assertFalse(a == w)
            self.assertTrue(w == WinPath("Q"))

    def test_handler_error_propagates(self):
        for i in range(HOT):
            p = Path(None if i % 5 == 0 else "Z")
            if i % 5 == 0:
                with self.assertRaises(AttributeError):
                    p.norm
            else:
                self.assertEqual(p.norm, "z")

    def test_dict_instances(self):
        for i in range(HOT):
            o = Plain(i)
            self.assertEqual(o.cached, 2 * i)
            o._cached = "set"
            self.assertEqual(o.cached, "set")

    def test_getter_replaced_on_class(self):
        class C:
            __slots__ = ("_v",)

            @property
            def v(self):
                try:
                    return self._v
                except AttributeError:
                    return "unset"

        c = C()
        want = "unset"
        for i in range(HOT):
            self.assertEqual(c.v, want)
            c._v = want = i
            if i == 99:
                del c._v
                want = "unset"
        C.v = property(lambda self: "replaced")
        self.assertEqual(c.v, "replaced")


def ref_bisect(a, x, lo=0, hi=None, key=None, right=False):
    if hi is None:
        hi = len(a)
    while lo < hi:
        mid = (lo + hi) // 2
        k = a[mid] if key is None else key(a[mid])
        if (x < k) if right else not (k < x):
            hi = mid
        else:
            lo = mid + 1
    return lo


class BisectKeywordTests(unittest.TestCase):
    def test_bounds(self):
        nums = list(range(0, 40, 2))
        for i in range(HOT):
            x = i % 45
            self.assertEqual(bisect.bisect_left(nums, x, lo=3), ref_bisect(nums, x, 3))
            self.assertEqual(
                bisect.bisect_right(nums, x, 2, hi=10), ref_bisect(nums, x, 2, 10, right=True)
            )
            self.assertEqual(bisect.bisect(nums, x, hi=None), ref_bisect(nums, x, right=True))
            self.assertEqual(bisect.bisect_left(nums, x, lo=7, hi=3), 7)

    def test_key_len(self):
        words = sorted("a bb ccc dddd eeeee ffffff".split(), key=len)
        for i in range(HOT):
            n = i % 8
            self.assertEqual(bisect.bisect_left(words, n, key=len), ref_bisect(words, n, key=len))
            self.assertEqual(
                bisect.bisect_right(words, n, key=len), ref_bisect(words, n, key=len, right=True)
            )
            self.assertEqual(
                bisect.bisect_left(words, n, lo=2, key=len), ref_bisect(words, n, 2, key=len)
            )

    def test_insort_keywords(self):
        for i in range(HOT):
            xs = [1, 3, 5, 7]
            bisect.insort(xs, 4, lo=1)
            self.assertEqual(xs, [1, 3, 4, 5, 7])
            ws = ["a", "ccc"]
            bisect.insort_left(ws, "bb", key=len)
            self.assertEqual(ws, ["a", "bb", "ccc"])
            ys = [5, 1, 2]
            bisect.insort_right(ys, 9, lo=1, hi=2)
            self.assertEqual(ys, [5, 1, 9, 2])

    def test_errors(self):
        for i in range(HOT // 10):
            with self.assertRaises(ValueError):
                bisect.bisect_left([1, 2], 1, lo=-1)
            with self.assertRaises(TypeError):
                bisect.bisect_left([1, 2], 1, lo="0")
            with self.assertRaises(TypeError):
                bisect.bisect_left([1, "a"], 2, lo=0)
            with self.assertRaises(IndexError):
                bisect.bisect_left([1, 2], 3, hi=5)

    def test_other_keys_and_sequences(self):
        class Rev:
            def __init__(self, v):
                self.v = v

            def __lt__(self, other):
                return self.v > other.v

        for i in range(HOT // 10):
            self.assertEqual(bisect.bisect_left([3, 2, 1], -2, key=lambda v: -v), 1)
            self.assertEqual(bisect.bisect_left((1, 2, 3), 2, lo=1), 1)
            self.assertEqual(bisect.bisect_left([Rev(3), Rev(1)], Rev(2), lo=0), 1)
            self.assertEqual(bisect.bisect_left([1.5, 2.5], 2, lo=0, key=None), 1)


class StrictZipDrainTests(unittest.TestCase):
    def test_rows_and_errors(self):
        a, b, c = [1, 2, 3], (4, 5, 6), [7, 8]
        for i in range(HOT):
            self.assertEqual(list(zip(a, b, strict=True)), [(1, 4), (2, 5), (3, 6)])
            self.assertEqual(tuple(zip(a, b, a, strict=True))[2], (3, 6, 3))
            with self.assertRaisesRegex(ValueError, "argument 2 is shorter than argument 1"):
                list(zip(a, c, strict=True))
            with self.assertRaisesRegex(ValueError, "argument 2 is longer than argument 1"):
                list(zip(c, a, strict=True))
            self.assertEqual(list(zip([], [], strict=True)), [])

    def test_sources_after_drain(self):
        for i in range(HOT):
            i1, i2 = iter([1, 2, 3]), iter((4, 5, 6))
            next(i1)
            next(i2)
            z = zip(i1, i2, strict=True)
            self.assertEqual(list(z), [(2, 5), (3, 6)])
            self.assertEqual(list(z), [])
            self.assertEqual((next(i1, "e1"), next(i2, "e2")), ("e1", "e2"))
            i1, i2 = iter([1, 2]), iter([3, 4, 5])
            with self.assertRaises(ValueError):
                list(zip(i1, i2, strict=True))
            self.assertEqual(next(i2, "end"), "end")

    def test_dict_sources(self):
        d = {1: 2, 3: 4, 5: 6}
        for i in range(HOT):
            self.assertEqual(list(zip(d, "abc", strict=True)), [(1, "a"), (3, "b"), (5, "c")])
            self.assertEqual(dict(zip("abc", d.values(), strict=True)), {"a": 2, "b": 4, "c": 6})


class LeafIteratorCollectTests(unittest.TestCase):
    def test_list_of_held_zip_in_a_callback(self):
        out = []

        def rec(f):
            out.append(f())
            return out[-1]

        for i in range(HOT):
            i1, i2 = iter([1, 2, 3]), iter((4, 5, 6))
            z = zip(i1, i2)
            self.assertEqual(rec(lambda: list(z)), [(1, 4), (2, 5), (3, 6)])
            z = zip(iter([1, 2]), iter([3, 4]))
            self.assertEqual(rec(lambda: tuple(z)), ((1, 3), (2, 4)))
            it = iter([1, 2, 3])
            self.assertEqual(rec(lambda: sorted(it)), [1, 2, 3])


class GroupbyKeyedDrainTests(unittest.TestCase):
    def test_groups(self):
        words = "the quick brown fox jumps over the lazy dog a bb".split()
        by_len = sorted(words, key=len)
        for i in range(HOT):
            w = by_len if i % 2 else words
            got = [(k, list(g)) for k, g in itertools.groupby(w, key=len)]
            want = []
            for x in w:
                if want and want[-1][0] == len(x):
                    want[-1][1].append(x)
                else:
                    want.append((len(x), [x]))
            self.assertEqual(got, want)

    def test_interleaved_steps(self):
        for i in range(HOT):
            gb = itertools.groupby(["aa", "bb", "c", "dd", "ee"], key=len)
            k1, g1 = next(gb)
            self.assertEqual(next(g1), "aa")
            k2, g2 = next(gb)
            self.assertEqual((k1, k2, list(g1)), (2, 1, []))
            self.assertEqual(list(g2), ["c"])
            self.assertEqual([(k, list(g)) for k, g in gb], [(2, ["dd", "ee"])])

    def test_keys_that_raise(self):
        for i in range(HOT // 10):
            gb = itertools.groupby(["a", "b", 1], key=len)
            k, g = next(gb)
            with self.assertRaises(TypeError):
                list(g)

    def test_mixed_numeric_keys(self):
        for i in range(HOT):
            got = [(k, list(g)) for k, g in itertools.groupby([1, 1.0, True, 2, -2], key=abs)]
            self.assertEqual(got, [(1, [1, 1.0, True]), (2, [2, -2])])


if __name__ == "__main__":
    unittest.main()
