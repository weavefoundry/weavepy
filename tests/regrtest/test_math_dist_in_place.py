"""`math.dist` of plain points computed in place by compiled code.

Points that are lists or tuples of up to sixteen ints and floats are read
where they sit; anything else takes the full call. Each case runs hot and
must agree with CPython: mixed ints and floats, lists and tuples,
infinities and NaNs, points of different sizes, large points, and
arguments taken the general way (bools, generators, a tuple subclass).
"""

import math
import unittest

N = 2000


class Pt(tuple):
    pass


class MathDistInPlaceTests(unittest.TestCase):
    def test_values(self):
        big = list(range(20))

        def run():
            out = None
            for i in range(N):
                out = (
                    math.dist((0, 0), (3, 4)),
                    math.dist([1.5, 2], (4.5, 6.0)),
                    math.dist((), ()),
                    math.dist((i,), (i + 2,)),
                    math.dist((0.1, 0.2, 0.3), (0.3, 0.2, 0.1)),
                    math.dist(big, [x * 2 for x in big]),
                    math.dist((True, 0), (0, 0)),
                    math.dist((x for x in (0, 0)), [6, 8]),
                    math.dist(Pt((1, 1)), (4, 5)),
                    math.dist((1e308, 1e308), (-1e308, -1e308)),
                )
            return out

        expected = (
            5.0,
            5.0,
            0.0,
            2.0,
            math.dist((0.1, 0.2, 0.3), (0.3, 0.2, 0.1)),
            math.sqrt(sum(x * x for x in range(20))),
            1.0,
            10.0,
            5.0,
            math.inf,
        )
        got = run()
        self.assertEqual(got[:5], expected[:5])
        self.assertAlmostEqual(got[5], expected[5])
        self.assertEqual(got[6:], expected[6:])

    def test_special_values(self):
        inf, nan = math.inf, math.nan

        def run():
            out = None
            for i in range(N):
                out = (
                    math.dist((inf, 0), (0, 0)),
                    math.dist((nan, 1), (0, 0)),
                    math.dist((inf, nan), (0, 0)),
                    math.dist((-inf,), (inf,)),
                )
            return out

        a, b, c, d = run()
        self.assertEqual((a, c, d), (inf, inf, inf))
        self.assertTrue(math.isnan(b))

    def test_errors(self):
        def run():
            errs = []
            for i in range(N):
                for p, q in (((1, 2), (1,)), ((1, "x"), (1, 2)), ([1], 3)):
                    try:
                        math.dist(p, q)
                    except (ValueError, TypeError) as e:
                        errs.append(type(e).__name__)
            return errs[-3:]

        self.assertEqual(run(), ["ValueError", "TypeError", "TypeError"])


if __name__ == "__main__":
    unittest.main()
