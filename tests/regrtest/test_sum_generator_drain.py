"""`sum()` of a fresh generator in a hot loop: empty and short ones,
scalar and non-scalar items, a body that calls or raises partway, and
generators already started, with CPython's totals and errors."""

import fractions
import unittest

N = 3000
L0 = []
L3 = [1, 2, 3]
F3 = [0.5, 1.5, 2.0]


class Money:
    def __init__(self, v):
        self.v = v

    def __add__(self, o):
        return Money(self.v + (o.v if isinstance(o, Money) else o))

    __radd__ = __add__


def gen_ret(xs):
    for x in xs:
        yield x
    return "ignored"


def gen_calls(xs):
    for x in xs:
        yield abs(x) + len(str(x))


def gen_raises(xs):
    for x in xs:
        yield x
    raise KeyError("after")


class SumGeneratorTest(unittest.TestCase):
    def test_empty(self):
        for _ in range(N):
            self.assertEqual(sum(x for x in L0), 0)
            self.assertEqual(sum((x for x in L0), 10), 10)
            self.assertEqual(sum((x for x in L0), 0.5), 0.5)

    def test_scalars(self):
        for i in range(N):
            self.assertEqual(sum(x * 2 for x in L3), 12)
            self.assertEqual(sum(x for x in F3), 4.0)
            self.assertEqual(sum((x for x in L3), i), i + 6)
            self.assertEqual(sum(x for x in L3 if x != 2), 4)

    def test_mixed_and_big(self):
        big = [2 ** 62, 2 ** 62, 2 ** 62]
        for _ in range(N):
            self.assertEqual(sum(x for x in big), 3 * 2 ** 62)
            r = sum(x for x in [1, 2.5, True])
            self.assertEqual((type(r), r), (float, 4.5))

    def test_objects(self):
        ms = [Money(1), Money(2)]
        for _ in range(N):
            r = sum(m for m in ms)
            self.assertEqual(r.v, 3)
            r = sum((fractions.Fraction(1, 3) for _ in range(3)))
            self.assertEqual(r, 1)

    def test_lists_and_errors(self):
        for _ in range(N // 10):
            self.assertEqual(sum(([x] for x in L3), []), [1, 2, 3])
            with self.assertRaises(TypeError):
                sum([x] for x in L3)
            with self.assertRaises(TypeError):
                sum(x for x in ["a", "b"])

    def test_return_and_calls(self):
        for _ in range(N):
            self.assertEqual(sum(gen_ret(L3)), 6)
            self.assertEqual(sum(gen_calls([-1, 22])), 3 + 24)

    def test_raises(self):
        for _ in range(N // 10):
            g = gen_raises(L3)
            with self.assertRaises(KeyError):
                sum(g)
            self.assertEqual(list(g), [])

    def test_started(self):
        for _ in range(N):
            g = (x for x in L3)
            self.assertEqual(next(g), 1)
            self.assertEqual(sum(g), 5)
            self.assertEqual(sum(g), 0)

    def test_side_effects(self):
        seen = []

        def track(xs):
            for x in xs:
                seen.append(x)
                yield x

        for _ in range(N // 10):
            seen.clear()
            self.assertEqual(sum(track(L3)), 6)
            self.assertEqual(seen, L3)


if __name__ == "__main__":
    unittest.main()
