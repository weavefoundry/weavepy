"""Leaf callbacks whose code runs past 64 instructions, `type` as a
`groupby` key, and `int.as_integer_ratio` of small ints.

A function whose exception handlers take it past 64 instructions (as
`statistics._exact_ratio`'s two `try` blocks do) still evaluates as a leaf
from `map`; its handlers run through the ordinary call. Each case runs hot
and must agree with CPython: plain and raising arguments, a value whose
handler path is taken, `type` keys over ints, bools, floats and an instance
whose `__class__` is overridden, and the ratio's exact types.
"""

import statistics
import unittest
from fractions import Fraction
from itertools import groupby

N = 3000


def _isfinite(x):
    return x == x and x not in (float("inf"), float("-inf"))


def ratio(x):
    try:
        return x.as_integer_ratio()
    except AttributeError:
        pass
    except (OverflowError, ValueError):
        assert not _isfinite(x)
        return (x, None)
    try:
        return (x.numerator, x.denominator)
    except AttributeError:
        msg = f"can't convert type '{type(x).__name__}' to numerator/denominator"
        raise TypeError(msg)


class Num:
    numerator = 3
    denominator = 4


class Masked:
    @property
    def __class__(self):
        return int


class LeafLongBodiesTests(unittest.TestCase):
    def test_long_body_through_map(self):
        self.assertGreater(len(ratio.__code__.co_code) // 2, 64)
        xs = [0, 1, -7, 2**70, 0.5, True, Fraction(1, 3)]

        def run():
            out = None
            for i in range(N):
                out = list(map(ratio, xs))
            return out

        self.assertEqual(
            run(), [(0, 1), (1, 1), (-7, 1), (2**70, 1), (1, 2), (1, 1), (1, 3)]
        )

    def test_handlers_still_run(self):
        inf = float("inf")
        xs = [1, Num(), inf, 2]

        def run():
            out = None
            for i in range(N):
                out = list(map(ratio, xs))
            return out

        self.assertEqual(run(), [(1, 1), (3, 4), (inf, None), (2, 1)])

        def bad():
            msg = None
            for i in range(N):
                try:
                    list(map(ratio, [1, "x"]))
                except TypeError as e:
                    msg = str(e)
            return msg

        self.assertEqual(bad(), "can't convert type 'str' to numerator/denominator")

    def test_mean(self):
        def run():
            out = None
            for i in range(N):
                out = (
                    statistics.mean([1, 2, 3, 4]),
                    statistics.mean([1, 2.5]),
                    statistics.mean([Fraction(1, 3), 1]),
                )
            return out

        self.assertEqual(run(), (2.5, 1.75, Fraction(2, 3)))

    def test_type_groupby_key(self):
        m = Masked()
        xs = [1, 2, True, False, 1.5, 3, m, m, "a"]

        def run():
            out = None
            for i in range(N):
                out = [(k, len(list(g))) for k, g in groupby(xs, type)]
            return out

        self.assertEqual(
            run(),
            [(int, 2), (bool, 2), (float, 1), (int, 1), (Masked, 2), (str, 1)],
        )

    def test_int_ratio_types(self):
        class I(int):
            pass

        def run():
            out = None
            for i in range(N):
                out = [x.as_integer_ratio() for x in (5, -3, True, I(4), 2**64)]
            return out

        got = run()
        self.assertEqual(got, [(5, 1), (-3, 1), (1, 1), (4, 1), (2**64, 1)])
        for n, d in got:
            self.assertIs(type(n), int)
            self.assertIs(type(d), int)


if __name__ == "__main__":
    unittest.main()
