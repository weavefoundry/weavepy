"""Named tuples as dict keys and set members, truth tests of several
classes in one loop, range slices and `len()` of a `mappingproxy` or a
`memoryview`: the native lanes match the general paths, overrides of
`__hash__`, `__eq__`, `__bool__` and `__len__` stay in charge, and a
class changed under a loop is asked again."""

import itertools
import sys
import types
import unittest
from collections import deque, namedtuple

N = 300

Point = namedtuple("Point", "x y")
Name = namedtuple("Name", "first last")
Deep = namedtuple("Deep", "p tag")


class Hashy(namedtuple("Hashy", "a b")):
    __slots__ = ()

    def __hash__(self):
        return 7


class Eqy(namedtuple("Eqy", "a b")):
    __slots__ = ()

    def __eq__(self, other):
        return isinstance(other, Eqy) and self.a == other.a

    def __hash__(self):
        return hash(self.a)


class T(tuple):
    pass


class KeyTests(unittest.TestCase):
    def test_dict_keys(self):
        for _ in range(N):
            d = {}
            for i in range(8):
                d[Point(i % 4, "k")] = i
            self.assertEqual(len(d), 4)
            self.assertEqual(d[Point(3, "k")], 7)
            self.assertEqual(d[(3, "k")], 7)
            self.assertEqual(d.get(Point(9, "k")), None)
            self.assertIn(Point(0, "k"), d)
            self.assertNotIn(Point(0, "z"), d)
            d[(1, "k")] = "tuple"
            self.assertEqual(d[Point(1, "k")], "tuple")
            self.assertIs(type(next(iter(d))), Point)
            self.assertEqual(d[Name(2, "k")], 6)
            self.assertEqual(d[T((2, "k"))], 6)
            del d[Point(2, "k")]
            with self.assertRaises(KeyError):
                d[Point(2, "k")]

    def test_set_members(self):
        for _ in range(N):
            s = {Point(1, 2), Point(1, 2), Name("a", "b"), (5, 6)}
            self.assertEqual(len(s), 3)
            self.assertIn(Point(1, 2), s)
            self.assertIn((1, 2), s)
            self.assertIn(Point(5, 6), s)
            self.assertIn(Name("a", "b"), s)
            self.assertNotIn(Point(2, 1), s)
            s.add(Point(9, 9))
            s.discard((9, 9))
            self.assertNotIn(Point(9, 9), s)
            self.assertEqual({Point(1, 2)} & {(1, 2)}, {(1, 2)})
            fs = frozenset([Point(1, "a")])
            self.assertIn(Point(1, "a"), fs)

    def test_hash_matches_tuple(self):
        for _ in range(N):
            self.assertEqual(hash(Point(1, "a")), hash((1, "a")))
            self.assertEqual(hash(Deep(Point(1, 2), "t")), hash(((1, 2), "t")))
            self.assertEqual(hash(T((1, 2, 3))), hash((1, 2, 3)))
            self.assertEqual(hash(Point(1.5, None)), hash((1.5, None)))
            self.assertEqual(hash(Point(10**30, True)), hash((10**30, True)))
        with self.assertRaises(TypeError):
            hash(Point([1], 2))
        with self.assertRaises(TypeError):
            {Point([1], 2): 1}
        with self.assertRaises(TypeError):
            Point({}, 2) in {Point(1, 2)}

    def test_other_item_kinds(self):
        for _ in range(N):
            d = {Point(1.5, None): "f", Point(True, b"x"): "b", Deep(Point(1, 2), "t"): "deep"}
            self.assertEqual(d[Point(1.5, None)], "f")
            self.assertEqual(d[(1, b"x")], "b")
            self.assertEqual(d[Deep(Point(1, 2), "t")], "deep")
            self.assertEqual(d[((1, 2), "t")], "deep")
            self.assertIn(Point(1.0, b"x"), d)
            obj = object()
            e = {Point(obj, 1): "o"}
            self.assertEqual(e[Point(obj, 1)], "o")
            self.assertNotIn(Point(object(), 1), e)

    def test_overrides(self):
        for _ in range(N):
            d = {Hashy(1, 2): "h"}
            self.assertEqual(d[Hashy(1, 2)], "h")
            self.assertNotIn((1, 2), d)
            self.assertEqual(hash(Hashy(1, 2)), 7)
            e = {Eqy(1, "x"): "e"}
            self.assertEqual(e[Eqy(1, "other")], "e")
            self.assertNotIn(Eqy(2, "x"), e)
            self.assertIn(Eqy(1, 0), {Eqy(1, 5)})

    def test_reference_counts(self):
        marker = object()
        before = sys.getrefcount(marker)
        d = {}
        for _ in range(N):
            d[Point(marker, 1)] = 1
            d[Point(marker, 1)]
            Point(marker, 1) in d
            hash(Point(marker, 2))
        self.assertEqual(sys.getrefcount(marker), before + 1)
        d.clear()
        self.assertEqual(sys.getrefcount(marker), before)


class Plain:
    pass


class WithBool:
    def __init__(self, v):
        self.v = v

    def __bool__(self):
        return self.v


class WithLen:
    def __init__(self, n):
        self.n = n

    def __len__(self):
        return self.n


class L(list):
    pass


class TruthTests(unittest.TestCase):
    def test_several_classes_in_one_loop(self):
        things = [
            (Plain(), True), (WithBool(True), True), (WithBool(False), False),
            (WithLen(0), False), (WithLen(3), True), (L(), False), (L([0]), True),
            (Point(0, 0), True), (T(()), False), (deque(), False), (deque([0]), True),
        ]
        for _ in range(N):
            for obj, want in things:
                if obj:
                    got = True
                else:
                    got = False
                self.assertIs(got, want, obj)
                self.assertIs(not obj, not want)
                self.assertIs(bool(obj), want)

    def test_unrolled_tests(self):
        a, b, c, d, e = Plain(), L([1]), Point(1, 2), deque([1]), WithLen(0)
        hits = 0
        for _ in range(N * 20):
            if a:
                hits += 1
            if b:
                hits += 1
            if c:
                hits += 1
            if d:
                hits += 1
            if e:
                hits += 100
        self.assertEqual(hits, N * 20 * 4)

    def test_class_changed_under_the_loop(self):
        class Flip:
            pass

        class Other:
            pass

        f, o = Flip(), Other()
        seen = []
        for i in range(400):
            if i == 200:
                Flip.__bool__ = lambda self: False
            if i == 300:
                del Flip.__bool__
                Flip.__len__ = lambda self: 0
            seen.append((bool(f), bool(o)))
            if f:
                pass
            if o:
                pass
        self.assertEqual(seen[:200], [(True, True)] * 200)
        self.assertEqual(seen[200:], [(False, True)] * 200)

    def test_bool_that_raises(self):
        class Bad:
            def __bool__(self):
                raise ValueError("no truth")

        b, p = Bad(), Plain()
        for _ in range(50):
            self.assertTrue(p)
            with self.assertRaises(ValueError):
                if b:
                    pass


class RangeSliceTests(unittest.TestCase):
    def test_against_lists(self):
        ranges = [range(0), range(7), range(3, 30, 4), range(20, -5, -3), range(-10, 10), range(5, 5), range(1, 2)]
        bounds = [None, 0, 1, 2, 5, -1, -2, -7, 100, -100]
        steps = [None, 1, 2, 3, -1, -2, -5, 100, -100]
        for r in ranges:
            xs = list(r)
            for a, b, c in itertools.product(bounds, bounds, steps):
                got = r[a:b:c]
                self.assertIs(type(got), range)
                self.assertEqual(list(got), xs[a:b:c], (r, a, b, c))
                self.assertEqual(len(got), len(xs[a:b:c]))

    def test_shapes_of_results(self):
        for _ in range(N):
            r = range(0, 100, 3)
            self.assertEqual(r[2:8], range(6, 24, 3))
            self.assertEqual(r[::-1], range(99, -3, -3))
            self.assertEqual(r[:0], range(0, 0, 3))
            self.assertEqual(r[5:], range(15, 102, 3))
            self.assertEqual(repr(range(10)[2:5]), "range(2, 5)")
            self.assertEqual(range(10)[::2][1:3], range(2, 6, 2))

    def test_wide_values_and_errors(self):
        big = range(0, 2**70, 2**65)
        self.assertEqual(list(big[1:3]), [2**65, 2**66])
        edge = range(sys.maxsize - 10, sys.maxsize)
        self.assertEqual(list(edge[-2:]), [sys.maxsize - 2, sys.maxsize - 1])
        self.assertEqual(list(edge[::-4]), [sys.maxsize - 1, sys.maxsize - 5, sys.maxsize - 9])
        self.assertEqual(len(range(10)[: 2**80]), 10)
        self.assertEqual(len(range(10)[-(2**80) :]), 10)
        with self.assertRaises(ValueError):
            range(10)[::0]
        with self.assertRaises(TypeError):
            range(10)["a":]

        class Idx:
            def __index__(self):
                return 3

        self.assertEqual(range(10)[Idx() :], range(3, 10))
        self.assertEqual(range(10)[: Idx() : Idx()], range(0, 3, 3))


class LenTests(unittest.TestCase):
    def test_mappingproxy(self):
        d = {"a": 1}
        mp = types.MappingProxyType(d)
        for i in range(N):
            self.assertEqual(len(mp), len(d))
            if i == 100:
                d["b"] = 2
        self.assertEqual(len(mp), 2)
        self.assertEqual(len(types.MappingProxyType({})), 0)
        self.assertEqual(len(type("C", (), {"x": 1}).__dict__) > 1, True)

    def test_memoryview(self):
        mv = memoryview(bytes(range(12)))
        shaped = mv.cast("B", (3, 4))
        words = memoryview(bytearray(16)).cast("I")
        for _ in range(N):
            self.assertEqual(len(mv), 12)
            self.assertEqual(len(shaped), 3)
            self.assertEqual(len(words), 4)
            self.assertEqual(len(mv[2:5]), 3)
            self.assertEqual(len(memoryview(b"")), 0)
        gone = memoryview(b"abc")
        gone.release()
        with self.assertRaises(ValueError):
            len(gone)


if __name__ == "__main__":
    unittest.main()
