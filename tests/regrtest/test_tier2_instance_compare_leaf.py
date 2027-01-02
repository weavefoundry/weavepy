"""Comparisons of plain instances in loops the tier-2 compiler takes, where
the class's comparison method is a pure leaf evaluated in place: `bool`
answers, `NotImplemented` falling back to the reflected method or
identity, a subclass's reflected method first, `!=` through `__eq__`,
ordering methods, raising methods, and non-`bool` answers."""

import dataclasses
import unittest

N = 20000


@dataclasses.dataclass
class P:
    x: int
    y: int


@dataclasses.dataclass(order=True)
class Q:
    x: int
    y: int


class V:
    def __init__(self, v):
        self.v = v

    def __eq__(self, other):
        if other.__class__ is self.__class__:
            return self.v == other.v
        return NotImplemented


class W(V):
    def __eq__(self, other):
        return "W"


class Odd:
    def __init__(self, v):
        self.v = v

    def __eq__(self, other):
        return self.v


class Raises:
    def __eq__(self, other):
        return self.missing == other


class Other:
    def __eq__(self, other):
        return "other"


def loop(f):
    """`f(i)` for every `i` below `N`, in a loop tier 2 compiles; the
    answers counted."""
    seen = {}
    for i in range(N):
        r = f(i)
        seen[r] = seen.get(r, 0) + 1
    return seen


class Tier2InstanceCompareTests(unittest.TestCase):
    def test_dataclass_eq(self):
        a = P(1, 2)
        twos = sum(1 for i in range(N) if i % 3 == 2)
        self.assertEqual(loop(lambda i: a == P(1, i % 3)), {False: N - twos, True: twos})
        r = {}
        for i in range(N):
            t = a == P(1, 2)
            r[t] = r.get(t, 0) + 1
        self.assertEqual(r, {True: N})
        r = {}
        for i in range(N):
            t = a != P(1, i)
            r[t] = r.get(t, 0) + 1
        self.assertEqual(r, {True: N - 1, False: 1})
        r = 0
        for i in range(N):
            if a == P(1, 2):
                r += 1
        self.assertEqual(r, N)

    def test_ordering(self):
        a = Q(1, 2)
        r = [0, 0, 0, 0]
        for i in range(N):
            b = Q(1, i % 4)
            r[0] += a < b
            r[1] += a <= b
            r[2] += a > b
            r[3] += a >= b
        q = N // 4
        self.assertEqual(r, [q, 2 * q, 2 * q, 3 * q])

    def test_not_implemented(self):
        a = V(1)
        r = {}
        for i in range(N):
            t = a == 1
            r[t] = r.get(t, 0) + 1
        self.assertEqual(r, {False: N})
        r = {}
        for i in range(N):
            t = a == Other()
            r[t] = r.get(t, 0) + 1
        self.assertEqual(r, {"other": N})
        r = {}
        for i in range(N):
            t = a == a
            r[t] = r.get(t, 0) + 1
        self.assertEqual(r, {True: N})

    def test_subclass_reflected_first(self):
        a, w = V(1), W(1)
        r = {}
        for i in range(N):
            t = a == w
            r[t] = r.get(t, 0) + 1
        self.assertEqual(r, {"W": N})
        r = {}
        for i in range(N):
            t = a == V(i % 2)
            r[t] = r.get(t, 0) + 1
        self.assertEqual(r, {False: N // 2, True: N // 2})

    def test_non_bool_answers(self):
        a = Odd(0)
        r = {}
        for i in range(N):
            a.v = i % 3
            t = a == Odd(5)
            r[t] = r.get(t, 0) + 1
        expected = {}
        for i in range(N):
            expected[i % 3] = expected.get(i % 3, 0) + 1
        self.assertEqual(r, expected)
        n = 0
        for i in range(N):
            a.v = i % 2
            if a != Odd(5):
                n += 1
        self.assertEqual(n, N // 2)

    def test_raising_method(self):
        a = Raises()
        caught = 0
        for i in range(N // 10):
            try:
                a == Raises()
            except AttributeError as e:
                caught += "missing" in str(e)
        self.assertEqual(caught, N // 10)


if __name__ == "__main__":
    unittest.main()
