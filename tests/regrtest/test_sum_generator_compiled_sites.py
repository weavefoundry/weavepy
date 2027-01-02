"""sum(gen) at a compiled call site: the generator's fast steps fold its
yields there, and a fold that stops short hands the total so far (and a
yield it couldn't fold) to the general call, which goes on from them.
Each shape runs enough times to reach compiled code."""

import unittest
from fractions import Fraction

ROUNDS = 400


def f(x):
    return x + 1


class Money:
    def __init__(self, v):
        self.v = v

    def __radd__(self, other):
        return Money(other + self.v)

    def __add__(self, other):
        o = other.v if isinstance(other, Money) else other
        return Money(self.v + o)


class SumGeneratorSiteTests(unittest.TestCase):
    def test_plain_sums(self):
        xs = [1, 2, 3, 4]
        for _ in range(ROUNDS):
            self.assertEqual(sum(x for x in xs), 10)
            self.assertEqual(sum(x * 2 for x in xs if x > 1), 18)
            self.assertEqual(sum(x for x in []), 0)
            self.assertEqual(sum(x for x in [7]), 7)

    def test_floats_and_big_ints(self):
        fs = [0.1] * 10
        big = [2**62, 2**62, 2**62]
        for _ in range(ROUNDS):
            self.assertEqual(sum(x for x in fs), 1.0)
            self.assertEqual(sum(x for x in big), 3 * 2**62)
            self.assertEqual(sum(x for x in [1, 2.5, 3]), 6.5)
            self.assertEqual(sum(x for x in [1, 1j]), 1 + 1j)

    def test_stop_short_midway(self):
        # (Later items take a call the fast steps don't run.)
        xs = list(range(10))
        want = sum(x if x < 5 else x + 1 for x in xs)
        for _ in range(ROUNDS):
            self.assertEqual(sum(x if x < 5 else f(x) for x in xs), want)

    def test_unfoldable_yield_midway(self):
        items = [1, 2, Fraction(1, 3), 4]
        for _ in range(ROUNDS):
            self.assertEqual(sum(x for x in items), Fraction(22, 3))
        ms = [1, 2, Money(5), 4]
        for _ in range(ROUNDS):
            self.assertEqual(sum(x for x in ms).v, 12)

    def test_body_with_calls(self):
        xs = [1, 2, 3]
        for _ in range(ROUNDS):
            self.assertEqual(sum(f(x) for x in xs), 9)
            self.assertEqual(sum(f(f(x)) for x in xs), 12)

    def test_errors(self):
        for _ in range(ROUNDS):
            with self.assertRaises(ZeroDivisionError):
                sum(1 // x for x in [1, 2, 0, 3])
            with self.assertRaises(TypeError):
                sum(x for x in [1, "a"])
            with self.assertRaises(TypeError):
                sum(x for x in ["a", "b"])

    def test_error_then_plain_sum(self):
        # (Nothing left over from a stopped fold reaches the next sum.)
        for _ in range(ROUNDS):
            try:
                sum(x for x in [1, 2, None])
            except TypeError:
                pass
            self.assertEqual(sum(x for x in [5, 6]), 11)

    def test_started_generator(self):
        for _ in range(ROUNDS):
            g = (x for x in [1, 2, 3, 4])
            self.assertEqual(next(g), 1)
            self.assertEqual(sum(g), 9)
            self.assertEqual(sum(g), 0)

    def test_generator_function(self):
        def gen(n):
            for i in range(n):
                yield i

        for _ in range(ROUNDS):
            self.assertEqual(sum(gen(5)), 10)
            g = gen(3)
            self.assertEqual(sum(g), 3)
            self.assertEqual(list(g), [])

    def test_generator_return_value_dropped(self):
        def gen():
            yield 1
            yield 2
            return 99

        for _ in range(ROUNDS):
            self.assertEqual(sum(gen()), 3)

    def test_nested_sums(self):
        m = [[1, 2], [3, 4], [5]]
        for _ in range(ROUNDS):
            self.assertEqual(sum(sum(y for y in row) for row in m), 15)

    def test_reentrant_radd(self):
        class Nest:
            def __radd__(self, other):
                return other + sum(x for x in [10, 20])

        for _ in range(ROUNDS):
            self.assertEqual(sum(x for x in [1, Nest(), 2]), 33)

    def test_with_start(self):
        for _ in range(ROUNDS):
            self.assertEqual(sum((x for x in [1, 2]), 10), 13)
            self.assertEqual(sum((x for x in [[1], [2]]), []), [1, 2])

    def test_shadowed_sum(self):
        def run():
            sum = lambda g: list(g)
            return sum(x for x in [1, 2])

        for _ in range(ROUNDS):
            self.assertEqual(run(), [1, 2])

    def test_mixed_shapes_one_site(self):
        def total(g):
            return sum(g)

        for i in range(ROUNDS):
            self.assertEqual(total(x for x in [1, 2]), 3)
            self.assertEqual(total(f(x) for x in [1, 2]), 5)
            self.assertEqual(total([4, 5]), 9)
            self.assertEqual(total(range(i % 4)), [0, 0, 1, 3][i % 4])


if __name__ == "__main__":
    unittest.main()
