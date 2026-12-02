"""`itertools.accumulate(xs, func)` with a callback that runs no Python
frame (`operator.add`, `max`, a small lambda): the in-place step matches
the general one for ints, floats and strs, with an initial value, at the
end, when the callback raises, for totals that aren't plain scalars and
for sources and callbacks only the general step can take."""

import itertools
import operator
import unittest
from fractions import Fraction
from itertools import accumulate

N = 200


def loop(it):
    out = []
    for x in it:
        out.append(x)
    return out


class AccumulateCallbackTests(unittest.TestCase):
    def test_operator_callbacks(self):
        xs = [3, 1, 4, 1, 5, 9, 2, 6]
        for _ in range(N):
            self.assertEqual(list(accumulate(xs, operator.add)), [3, 4, 8, 9, 14, 23, 25, 31])
            self.assertEqual(loop(accumulate(xs, operator.mul)), [3, 3, 12, 12, 60, 540, 1080, 6480])
            self.assertEqual(list(accumulate(xs, max)), [3, 3, 4, 4, 5, 9, 9, 9])
            self.assertEqual(loop(accumulate(xs, min)), [3, 1, 1, 1, 1, 1, 1, 1])
            self.assertEqual(list(accumulate(xs, operator.sub)), [3, 2, -2, -3, -8, -17, -19, -25])
            self.assertEqual(list(accumulate(xs, operator.xor))[-1], 3 ^ 1 ^ 4 ^ 1 ^ 5 ^ 9 ^ 2 ^ 6)

    def test_lambdas(self):
        xs = [1.5, 2.0, 0.5]
        for _ in range(N):
            self.assertEqual(list(accumulate(xs, lambda a, b: a + b)), [1.5, 3.5, 4.0])
            self.assertEqual(loop(accumulate(xs, lambda a, b: a * b)), [1.5, 3.0, 1.5])
            self.assertEqual(list(accumulate("abc", lambda a, b: a + b)), ["a", "ab", "abc"])
            self.assertEqual(list(accumulate([1, 2, 3], lambda a, b: b)), [1, 2, 3])
            k = 10
            self.assertEqual(list(accumulate([1, 2, 3], lambda a, b: a + b + k)), [1, 13, 26])

    def test_initial_and_empty(self):
        for _ in range(N):
            self.assertEqual(list(accumulate([1, 2], operator.add, initial=10)), [10, 11, 13])
            self.assertEqual(list(accumulate([], operator.add, initial=7)), [7])
            self.assertEqual(list(accumulate([], operator.add)), [])
            self.assertEqual(list(accumulate([5], operator.add)), [5])
            # (`initial=None` is no initial value.)
            self.assertEqual(list(accumulate((), max, initial=None)), [])
            self.assertEqual(list(accumulate([2, 1], max, initial=None)), [2, 2])

    def test_big_ints_and_mixed(self):
        big = 2**62
        for _ in range(N):
            self.assertEqual(list(accumulate([big, big, big], operator.add)), [big, 2 * big, 3 * big])
            self.assertEqual(list(accumulate([1, 2.5, 3], operator.add)), [1, 3.5, 6.5])
            self.assertEqual(list(accumulate([True, True, 2], operator.add)), [True, 2, 4])
            self.assertEqual(
                list(accumulate([Fraction(1, 2), Fraction(1, 3)], operator.add)),
                [Fraction(1, 2), Fraction(5, 6)],
            )

    def test_totals_that_are_containers(self):
        for _ in range(N):
            rows = [[1], [2], [3]]
            got = list(accumulate(rows, operator.add))
            self.assertEqual(got, [[1], [1, 2], [1, 2, 3]])
            self.assertIs(got[0], rows[0])
            self.assertEqual(list(accumulate([(1,), (2,)], operator.add)), [(1,), (1, 2)])
            sets = [{1}, {2}, {1, 3}]
            self.assertEqual(list(accumulate(sets, operator.or_))[-1], {1, 2, 3})

    def test_callback_raises_midway(self):
        for _ in range(20):
            it = accumulate([1, 2, "x", 4], operator.add)
            self.assertEqual(next(it), 1)
            self.assertEqual(next(it), 3)
            with self.assertRaises(TypeError):
                next(it)
            it = accumulate([4, 2, 0, 1], operator.floordiv)
            self.assertEqual([next(it), next(it)], [4, 2])
            with self.assertRaises(ZeroDivisionError):
                next(it)

    def test_python_callbacks_and_generator_sources(self):
        calls = []

        def add(a, b):
            calls.append((a, b))
            return a + b

        self.assertEqual(list(accumulate([1, 2, 3], add)), [1, 3, 6])
        self.assertEqual(calls, [(1, 2), (3, 3)])
        self.assertEqual(list(accumulate((x for x in [1, 2, 3]), operator.add)), [1, 3, 6])
        self.assertEqual(list(accumulate(map(int, "123"), operator.mul)), [1, 2, 6])
        self.assertEqual(list(accumulate(iter({"a": 1, "b": 2}), operator.add)), ["a", "ab"])

    def test_interleaved_with_source_mutation(self):
        xs = [1, 2, 3]
        it = accumulate(xs, operator.add)
        self.assertEqual(next(it), 1)
        xs.append(10)
        self.assertEqual(list(it), [3, 6, 16])
        self.assertEqual(next(it, "done"), "done")

    def test_running_total_of_instances(self):
        class V:
            def __init__(self, n):
                self.n = n

            def __add__(self, other):
                return V(self.n + other.n)

        got = list(accumulate([V(1), V(2), V(3)], operator.add))
        self.assertEqual([v.n for v in got], [1, 3, 6])


if __name__ == "__main__":
    unittest.main()
