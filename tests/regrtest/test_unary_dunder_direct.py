"""Compiled unary operators (`-x`, `+x`, `~x`) call a class's Python
operator method directly at sites that see instances; the results,
`not x`, a missing method's TypeError, raises (caught in the frame or
past it), sites mixing numbers and instances, and methods replaced later
match the general operators."""

import fractions
import unittest


class V:
    def __init__(self, x):
        self.x = x
        self.calls = 0

    def __neg__(self):
        self.calls += 1
        return V(-self.x)

    def __pos__(self):
        self.calls += 1
        return self

    def __invert__(self):
        self.calls += 1
        return ~self.x

    def __bool__(self):
        return self.x != 0


class NoNeg:
    pass


class Raiser:
    def __neg__(self):
        raise KeyError("neg")


class UnaryDunderDirect(unittest.TestCase):
    def test_results(self):
        v = V(3)
        for i in range(3000):
            self.assertEqual((-v).x, -3)
            self.assertIs(+v, v)
            self.assertEqual(~v, -4)
        self.assertEqual(v.calls, 9000)

    def test_not_and_missing(self):
        v, z = V(1), V(0)
        for i in range(1000):
            self.assertIs(not v, False)
            self.assertIs(not z, True)
            with self.assertRaises(TypeError) as cm:
                -NoNeg()
            self.assertEqual(str(cm.exception), "bad operand type for unary -: 'NoNeg'")

    def test_mixed_site(self):
        items = [V(2), 5, 2.5, V(-1), True, fractions.Fraction(1, 3)]
        for _ in range(600):
            out = []
            for x in items:
                y = -x
                out.append(y.x if isinstance(y, V) else y)
            self.assertEqual(out, [-2, -5, -2.5, 1, -1, fractions.Fraction(-1, 3)])

    def test_raises(self):
        r = Raiser()
        n = 0
        for i in range(1000):
            try:
                -r
            except KeyError:
                n += 1
        self.assertEqual(n, 1000)

        def neg(o):
            return -o

        for i in range(1000):
            with self.assertRaises(KeyError):
                neg(r)
            self.assertEqual(neg(V(i)).x, -i)

    def test_replaced(self):
        class C:
            def __neg__(self):
                return 1

        c = C()
        n = 0
        for i in range(1000):
            n += -c
        C.__neg__ = lambda self: 10
        for i in range(1000):
            n += -c
        del C.__neg__
        with self.assertRaises(TypeError):
            -c
        self.assertEqual(n, 11000)

    def test_generator_caller(self):
        v = V(2)

        def g():
            for i in range(500):
                yield (-v).x

        self.assertEqual(sum(g()), -1000)


if __name__ == "__main__":
    unittest.main()
