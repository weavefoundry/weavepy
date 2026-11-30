"""Compiled `abs(obj)` of an instance whose class's `__abs__` is a Python
function calls it directly (in place when a warm pure leaf); the
results (any type, `abs()` doesn't check them), a missing `__abs__`'s
TypeError, raises caught in the frame or past it, numbers and instances
at one site, and a method replaced later match the general call."""

import fractions
import unittest


class V:
    def __init__(self, x):
        self.x = x

    def __abs__(self):
        return V(self.x if self.x >= 0 else -self.x)


class Const:
    def __abs__(self):
        return "abs"


class Boom:
    def __abs__(self):
        raise KeyError("abs")


class NoAbs:
    pass


class AbsDunderDirect(unittest.TestCase):
    def test_results(self):
        vs = [V(i - 50) for i in range(100)]
        c = Const()
        out = []
        for _ in range(100):
            for v in vs:
                out.append(abs(v).x)
            self.assertEqual(abs(c), "abs")
        self.assertEqual(out[:3], [50, 49, 48])
        mixed = [V(-3), -4, 2.5, fractions.Fraction(-1, 3), Const()]
        res = []
        for _ in range(1000):
            for m in mixed:
                r = abs(m)
                res.append(r.x if isinstance(r, V) else r)
        self.assertEqual(res[:5], [3, 4, 2.5, fractions.Fraction(1, 3), "abs"])

    def test_errors(self):
        n = 0
        for i in range(1000):
            try:
                abs(Boom())
            except KeyError:
                n += 1
            with self.assertRaises(TypeError) as cm:
                abs(NoAbs())
        self.assertEqual(n, 1000)
        self.assertIn("bad operand type for abs()", str(cm.exception))

        def outer():
            return abs(Boom())

        for i in range(500):
            with self.assertRaises(KeyError):
                outer()

    def test_replaced(self):
        class K:
            def __abs__(self):
                return 1

        k = K()
        out = []
        for i in range(2000):
            out.append(abs(k))
        K.__abs__ = lambda self: 2
        for i in range(2000):
            out.append(abs(k))
        self.assertEqual((out.count(1), out.count(2)), (2000, 2000))


if __name__ == "__main__":
    unittest.main()
