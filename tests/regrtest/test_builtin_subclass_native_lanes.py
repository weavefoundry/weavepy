"""Subclasses of `list`, `tuple`, `set`, `frozenset` and `dict` that
inherit `__eq__` and `__iter__`: equality, set iteration and `sum()` take
native lanes that match the general paths; overrides of `__eq__`,
`__ne__` and `__iter__` stay in charge; `sum()` over an `array.array` or
a deque matches a loop's."""

import array
import collections
import unittest
from collections import deque, namedtuple
from fractions import Fraction

N = 300


class L(list):
    pass


class T(tuple):
    pass


class S(set):
    pass


class F(frozenset):
    pass


class D(dict):
    pass


class LEq(list):
    def __eq__(self, other):
        return "custom"

    __hash__ = None


class TNe(tuple):
    def __ne__(self, other):
        return "ne"


class LIter(list):
    def __iter__(self):
        return iter([100])


class SIter(set):
    def __iter__(self):
        return iter([7, 7])


Point = namedtuple("Point", "x y")


class Loud:
    def __init__(self, v):
        self.v = v
        self.asked = 0

    def __eq__(self, other):
        self.asked += 1
        return isinstance(other, Loud) and self.v == other.v

    __hash__ = None


def loop(it):
    out = []
    for x in it:
        out.append(x)
    return out


class EqualityTests(unittest.TestCase):
    def test_sequences(self):
        for _ in range(N):
            self.assertTrue(L([1, 2, "a"]) == L([1, 2, "a"]))
            self.assertTrue(L([1, 2]) == [1, 2])
            self.assertTrue([1, 2] == L([1, 2]))
            self.assertFalse(L([1, 2]) == L([1, 3]))
            self.assertFalse(L([1, 2]) == L([1, 2, 3]))
            self.assertTrue(L([1, 2]) != L([2, 1]))
            self.assertTrue(T((1, 2.5, "x")) == T((1, 2.5, "x")))
            self.assertTrue(T((1, 2)) == (1, 2))
            self.assertTrue((1, 2) == T((1, 2)))
            self.assertFalse(T((1, 2)) != (1, 2))
            self.assertFalse(L([1, 2]) == T((1, 2)))
            self.assertFalse(T((1, 2)) == [1, 2])
            self.assertTrue(L([1, 2]) != (1, 2))
            self.assertTrue(L([[1], (2, "a")]) == [[1], (2, "a")])
            self.assertTrue(T(()) == T(()))

    def test_named_tuples(self):
        for _ in range(N):
            self.assertEqual(Point(1, 2), Point(1, 2))
            self.assertEqual(Point(1, 2), (1, 2))
            self.assertNotEqual(Point(1, 2), Point(2, 1))
            self.assertNotEqual(Point(1, 2), [1, 2])
            self.assertEqual(Point("a", 1.5), T(("a", 1.5)))
            self.assertIn(Point(1, 2), [Point(0, 0), Point(1, 2)])
            self.assertEqual([Point(1, 2), Point(3, 4)].index((3, 4)), 1)

    def test_sets_and_dicts(self):
        for _ in range(N):
            self.assertTrue(S({1, 2, 3}) == S({3, 2, 1}))
            self.assertTrue(S({1, 2}) == {1, 2})
            self.assertTrue(S({1, 2}) == frozenset({1, 2}))
            self.assertTrue(F({1, 2}) == S({1, 2}))
            self.assertFalse(S({1, 2}) == S({1, 2, 3}))
            self.assertTrue(S({1}) != {2})
            self.assertFalse(S({1, 2}) == [1, 2])
            self.assertTrue(D(a=1, b=2) == D(b=2, a=1))
            self.assertTrue(D(a=1) == {"a": 1})
            self.assertTrue({"a": 1} == D(a=1))
            self.assertFalse(D(a=1) == D(a=2))
            self.assertFalse(D(a=1) == L([("a", 1)]))

    def test_numbers_and_nans(self):
        nan = float("nan")
        for _ in range(N):
            self.assertTrue(L([1, 2.0, True]) == L([1.0, 2, 1]))
            self.assertTrue(T((nan,)) == T((nan,)))
            self.assertFalse(T((float("nan"),)) == T((float("nan"),)))
            self.assertTrue(L([Fraction(1, 2)]) == L([0.5]))
            self.assertTrue(T((10**30,)) == T((10**30,)))

    def test_elements_with_eq(self):
        for _ in range(50):
            a, b = Loud(1), Loud(1)
            self.assertTrue(L([a, 2]) == L([b, 2]))
            self.assertGreater(a.asked + b.asked, 0)
            self.assertFalse(T((Loud(1),)) == T((Loud(2),)))
            same = Loud(5)
            self.assertTrue(L([same]) == L([same]))
            self.assertEqual(same.asked, 0)

    def test_overrides_stay_in_charge(self):
        for _ in range(N):
            self.assertEqual(LEq([1]) == LEq([1]), "custom")
            self.assertEqual(LEq([1]) == [1], "custom")
            self.assertEqual([1] == LEq([1]), "custom")
            self.assertEqual(TNe((1,)) != TNe((1,)), "ne")
            self.assertEqual(TNe((1,)) != (2,), "ne")
            self.assertTrue(TNe((1,)) == (1,))
            od = collections.OrderedDict(a=1, b=2)
            od2 = collections.OrderedDict(b=2, a=1)
            self.assertFalse(od == od2)
            self.assertTrue(collections.Counter(a=1, b=0) == collections.Counter(a=1))

    def test_other_operands(self):
        class Anything:
            def __eq__(self, other):
                return True

        for _ in range(50):
            self.assertTrue(L([1]) == Anything())
            self.assertTrue(Anything() == T((1,)))
            self.assertFalse(L([1]) == object())
            self.assertFalse(S({1}) == None)  # noqa: E711
            self.assertTrue(D(a=1) != 5)


class IterationTests(unittest.TestCase):
    def test_set_subclass_loops(self):
        s = S(range(10))
        f = F("abc")
        for _ in range(N):
            self.assertEqual(sorted(loop(s)), list(range(10)))
            self.assertEqual(sorted(loop(f)), ["a", "b", "c"])
            self.assertEqual(sorted(x for x in s if x % 2), [1, 3, 5, 7, 9])
            self.assertEqual(len(list(s)), 10)
            self.assertEqual(sorted(S("hello")), ["e", "h", "l", "o"])
        self.assertEqual(loop(S()), [])

    def test_set_subclass_size_change_raises(self):
        for _ in range(50):
            s = S({1, 2, 3})
            with self.assertRaises(RuntimeError):
                for x in s:
                    s.add(x + 100)

    def test_overridden_iter(self):
        for _ in range(N):
            self.assertEqual(loop(SIter({1, 2, 3})), [7, 7])
            self.assertEqual(list(SIter({1})), [7, 7])
            self.assertEqual(sum(SIter({1})), 14)
            self.assertEqual(loop(LIter([1, 2])), [100])
            self.assertEqual(sum(LIter([1, 2])), 100)


class SumTests(unittest.TestCase):
    def test_arrays(self):
        ints = array.array("i", range(50))
        longs = array.array("q", [2**40, -(2**40), 7])
        floats = array.array("d", [0.5, 1.5, 2.0])
        small = array.array("B", [255, 255])
        for _ in range(N):
            self.assertEqual(sum(ints), 1225)
            self.assertEqual(sum(ints, 10), 1235)
            self.assertEqual(sum(longs), 7)
            self.assertEqual(sum(floats), 4.0)
            self.assertEqual(sum(floats, 1), 5.0)
            self.assertEqual(sum(small), 510)
            self.assertEqual(sum(array.array("i")), 0)
        self.assertIs(type(sum(floats)), float)
        self.assertIs(type(sum(ints)), int)

    def test_deques_and_subclasses(self):
        d = deque(range(10))
        d.popleft()
        d.appendleft(100)
        for _ in range(N):
            self.assertEqual(sum(d), 145)
            self.assertEqual(sum(deque([0.5, 0.25])), 0.75)
            self.assertEqual(sum(L([1, 2, 3])), 6)
            self.assertEqual(sum(T((1.5, 2.5))), 4.0)
            self.assertEqual(sum(S({1, 2, 3}), 4), 10)
            self.assertEqual(sum(L([Fraction(1, 2), Fraction(1, 2)])), 1)
            self.assertEqual(sum(L([[1], [2]]), []), [1, 2])
            self.assertEqual(sum(deque([10**30, 1])), 10**30 + 1)
        with self.assertRaises(TypeError):
            sum(L(["a", "b"]))
        with self.assertRaises(TypeError):
            sum(deque(["a"]))

    def test_add_that_mutates_the_source(self):
        d = deque()

        class Grow:
            def __init__(self, n):
                self.n = n

            def __radd__(self, other):
                if self.n:
                    d.append(Grow(0))
                return other + 1

        d.append(Grow(1))
        with self.assertRaises(RuntimeError):
            sum(d)


if __name__ == "__main__":
    unittest.main()
