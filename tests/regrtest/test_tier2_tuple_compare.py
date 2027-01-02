"""Comparisons in hot loops that no Python code answers (ints, floats,
strings, tuples and lists of them) skip the generic comparison; the
results of every operator, as values and as conditions, nested and
mixed-kind sequences, NaN, big ints, and operands whose comparison runs
`__eq__` or `__lt__` (an instance inside a tuple, a str subclass) or
raises match the general comparison."""

import unittest


class Eq:
    calls = 0

    def __init__(self, v):
        self.v = v

    def __eq__(self, o):
        Eq.calls += 1
        return isinstance(o, Eq) and self.v == o.v

    __hash__ = None


class S(str):
    def __eq__(self, o):
        return True

    __hash__ = str.__hash__


class Tier2TupleCompare(unittest.TestCase):
    def test_values_and_conditions(self):
        out = []
        n = 0
        for i in range(20000):
            a = (i, i & 7)
            b = (i, 3)
            r = (a == b, a != b, a < b, a <= b, a > b, a >= b)
            if i < 8:
                out.append(r)
            if a == b:
                n += 1
            if (i, "x") < (i, "y"):
                n += 1
        self.assertEqual(n, 2500 + 20000)
        self.assertEqual(out[3], (True, False, False, True, False, True))
        self.assertEqual(out[0], (False, True, True, True, False, False))

    def test_mixed_and_nested(self):
        n = 0
        nan = float("nan")
        big = 2**80
        for i in range(10000):
            n += ((i, (1, 2.5)) == (i, (1, 2.5)))
            n += ([i, "a"] < [i, "b"])
            n += ((nan,) == (nan,))
            n += ((big + i,) > (big,))
            n += ((i, 1) == (i, 1.0))
            n += ((1,) < (1, 0))
        # (Six true a step, but `(big,) > (big,)` at the first.)
        self.assertEqual(n, 59999)

    def test_dunders_and_raises(self):
        Eq.calls = 0
        n = 0
        for i in range(5000):
            n += ((i, Eq(1)) == (i, Eq(1)))
            n += (S("a") == "b")
            n += ((i, S("a")) == (i, "b"))
        self.assertEqual(n, 15000)
        self.assertEqual(Eq.calls, 5000)
        for i in range(2000):
            with self.assertRaises(TypeError):
                (i, 1) < (i, "a")
            with self.assertRaises(TypeError):
                (i, None) < (i, 1)


if __name__ == "__main__":
    unittest.main()
