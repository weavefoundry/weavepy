"""The comparisons functools.total_ordering derives (a >= b over a
class's __lt__, and the other eleven), in loops warm enough to compile:
their answers, NotImplemented roots, equality overrides, subclasses and
errors match the methods' own."""

import functools
import unittest

N = 400


@functools.total_ordering
class L:
    def __init__(self, v):
        self.v = v

    def __eq__(self, o):
        return self.v == o.v

    def __lt__(self, o):
        return self.v < o.v


@functools.total_ordering
class LE:
    def __init__(self, v):
        self.v = v

    def __eq__(self, o):
        return self.v == o.v

    def __le__(self, o):
        return self.v <= o.v


@functools.total_ordering
class G:
    def __init__(self, v):
        self.v = v

    def __eq__(self, o):
        return self.v == o.v

    def __gt__(self, o):
        return self.v > o.v


@functools.total_ordering
class GE:
    def __init__(self, v):
        self.v = v

    def __eq__(self, o):
        return self.v == o.v

    def __ge__(self, o):
        return self.v >= o.v


def table(a, b):
    return (a < b, a <= b, a > b, a >= b)


class DerivedTests(unittest.TestCase):
    def check(self, cls):
        vals = [cls(1), cls(2), cls(1)]
        want = {}
        for x in range(3):
            for y in range(3):
                want[x, y] = table(vals[x].v, vals[y].v)
        for _ in range(N):
            for x in range(3):
                for y in range(3):
                    a, b = vals[x], vals[y]
                    self.assertEqual((a < b, a <= b, a > b, a >= b), want[x, y])

    def test_each_root(self):
        for cls in (L, LE, G, GE):
            with self.subTest(cls=cls.__name__):
                self.check(cls)

    def test_branches(self):
        a, b, c = L(1), L(2), L(1)
        hits = 0
        for _ in range(N):
            if a >= b:
                hits += 100
            if a <= c:
                hits += 1
            if b > a:
                hits += 1
            while not (a > c):
                hits += 1
                break
        self.assertEqual(hits, 3 * N)


@functools.total_ordering
class Odd:
    def __init__(self, v):
        self.v = v

    def __eq__(self, o):
        if not isinstance(o, Odd):
            return NotImplemented
        return self.v == o.v

    def __lt__(self, o):
        if not isinstance(o, Odd):
            return NotImplemented
        return self.v < o.v


class Num:
    def __init__(self, v):
        self.v = v

    def __le__(self, o):
        return "num-le"


@functools.total_ordering
class Vec:
    def __init__(self, v):
        self.v = v

    def __eq__(self, o):
        return self.v == o.v

    def __lt__(self, o):
        return [self.v < o.v]


@functools.total_ordering
class NeOwn:
    def __init__(self, v):
        self.v = v

    def __eq__(self, o):
        return self.v == o.v

    def __ne__(self, o):
        return "own-ne"

    def __lt__(self, o):
        return self.v < o.v


class Sub(L):
    def __eq__(self, o):
        return True


class EdgeTests(unittest.TestCase):
    def test_not_implemented(self):
        a = Odd(1)
        for _ in range(N):
            self.assertIs(a >= Odd(0), True)
            with self.assertRaises(TypeError):
                a >= 3
            self.assertEqual(a >= Num(0), "num-le")

    def test_non_bool_root(self):
        a, b = Vec(1), Vec(2)
        for _ in range(N):
            # `not [True]` is False; `[False] or ...` is the (true) list.
            self.assertIs(a >= b, False)
            self.assertEqual(b <= a, [False])
            self.assertEqual(a <= b, [True])

    def test_own_ne(self):
        a, b = NeOwn(1), NeOwn(1)
        for _ in range(N):
            self.assertEqual(a > b, "own-ne")
            self.assertEqual(NeOwn(2) > a, "own-ne")
            self.assertIs(a > NeOwn(2), False)

    def test_subclass_equality(self):
        a, s = L(1), Sub(1)
        for _ in range(N):
            self.assertEqual(a <= s, True)
            self.assertEqual(s <= a, True)
            self.assertEqual(L(2) > Sub(1), True)
            self.assertEqual(Sub(1) > L(1), False)

    def test_errors_propagate(self):
        a = L(1)

        class Bare:
            pass

        for _ in range(50):
            with self.assertRaises(AttributeError):
                a >= Bare()

    def test_redefined_root(self):
        @functools.total_ordering
        class R:
            def __init__(self, v):
                self.v = v

            def __eq__(self, o):
                return self.v == o.v

            def __lt__(self, o):
                return self.v < o.v

        a, b = R(1), R(2)
        for _ in range(N):
            self.assertIs(a >= b, False)
        R.__lt__ = lambda self, o: self.v > o.v
        for _ in range(N):
            self.assertIs(a >= b, True)


if __name__ == "__main__":
    unittest.main()
