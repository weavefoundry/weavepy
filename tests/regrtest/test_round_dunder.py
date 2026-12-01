"""`round(obj)` and `round(obj, n)` of an instance whose class's
`__round__` is a Python function: found through the class's cache and
called with the instance (its `ndigits` default bound when left out);
the results, a method without the parameter (a TypeError for
`round(x, n)`), a raise, an `int` subclass, `Fraction`, and a method
replaced later all match the general call."""

import fractions
import unittest


class R:
    def __init__(self, v):
        self.v = v

    def __round__(self, ndigits=None):
        return (self.v, ndigits)


class NoArg:
    def __round__(self):
        return "noarg"


class Boom:
    def __round__(self, nd=None):
        raise KeyError("round")


class MyInt(int):
    def __round__(self, nd=None):
        return "myint"


class RoundDunder(unittest.TestCase):
    def test_values(self):
        out = []
        for i in range(2000):
            out.append((round(R(i)), round(R(i), 2), round(R(i), None), round(NoArg()),
                        round(MyInt(3)), round(fractions.Fraction(7, 2)), round(fractions.Fraction(7, 3), 1)))
        self.assertEqual(out[5], ((5, None), (5, 2), (5, None), "noarg", "myint", 4, fractions.Fraction(23, 10)))

    def test_errors(self):
        for i in range(500):
            with self.assertRaises(TypeError):
                round(NoArg(), 1)
            with self.assertRaises(KeyError):
                round(Boom())

    def test_replaced(self):
        class K:
            def __round__(self, nd=None):
                return 1

        out = []
        for i in range(1000):
            out.append(round(K()))
        K.__round__ = lambda self, nd=None: 2
        for i in range(1000):
            out.append(round(K()))
        self.assertEqual((out.count(1), out.count(2)), (1000, 1000))


if __name__ == "__main__":
    unittest.main()
