"""Compiled `n <op> obj` of a plain number (`int`, `float`, `bool`) and an
instance whose class's reflected method (`__radd__`, `__rmul__`, ...) is
a Python function calls it directly as `method(obj, n)`; the results and
the operand order, every operator, augmented forms, `NotImplemented`
(the operator's `TypeError`, its operands in written order), a missing
reflected method, raises, builtin subclasses, `**`, sites mixing numbers
and instances, and methods replaced later match the general operator."""

import unittest


class V:
    def __init__(self, x):
        self.x = x

    def __radd__(self, o):
        return ("radd", o, self.x)

    def __rsub__(self, o):
        return ("rsub", o, self.x)

    def __rmul__(self, o):
        return V(o * self.x)

    def __rtruediv__(self, o):
        return o / self.x

    def __rfloordiv__(self, o):
        return o // self.x

    def __rmod__(self, o):
        return o % self.x

    def __rlshift__(self, o):
        return o << self.x

    def __rrshift__(self, o):
        return o >> self.x

    def __rand__(self, o):
        return o & self.x

    def __ror__(self, o):
        return o | self.x

    def __rxor__(self, o):
        return o ^ self.x

    def __rmatmul__(self, o):
        return "rmatmul"

    def __rpow__(self, o):
        return "rpow"


class NI:
    def __radd__(self, o):
        return NotImplemented


class Boom:
    def __rmul__(self, o):
        raise KeyError("rmul")


class Plain:
    pass


class MyInt(int):
    def __radd__(self, o):
        return "myint"


class ReflectedNumberOps(unittest.TestCase):
    def test_every_operator(self):
        v = V(3)
        out = []
        for i in range(2000):
            out.append((
                i + v, 2.5 - v, (2 * v).x, 12 / v, 13 // v, 14 % v, 1 << v,
                64 >> v, 7 & v, 4 | v, 6 ^ v, 5 @ v, 2 ** v, True + v,
            ))
        self.assertEqual(out[7], (
            ("radd", 7, 3), ("rsub", 2.5, 3), 6, 4.0, 4, 2, 8, 8, 3, 7, 5,
            "rmatmul", "rpow", ("radd", True, 3),
        ))

    def test_augmented_and_mixed(self):
        v = V(2)
        acc = []
        for i in range(2000):
            t = i
            t += v
            acc.append(t)
        self.assertEqual(acc[5], ("radd", 5, 2))
        mixed = [V(1), 2, 2.5, V(4)]
        res = []
        for i in range(1000):
            for m in mixed:
                r = 10 * m
                res.append(r.x if isinstance(r, V) else r)
        self.assertEqual(res[:4], [10, 20, 25.0, 40])

    def test_errors(self):
        for i in range(1000):
            with self.assertRaises(TypeError) as cm:
                1 + NI()
            with self.assertRaises(TypeError) as pm:
                1 + Plain()
            with self.assertRaises(KeyError):
                3 * Boom()
            with self.assertRaises(TypeError) as am:
                x = 1
                x += NI()
        self.assertEqual(str(cm.exception), "unsupported operand type(s) for +: 'int' and 'NI'")
        self.assertEqual(str(pm.exception), "unsupported operand type(s) for +: 'int' and 'Plain'")
        self.assertEqual(str(am.exception), "unsupported operand type(s) for +=: 'int' and 'NI'")

    def test_builtin_subclass_and_replaced(self):
        for i in range(1000):
            self.assertEqual(1 + MyInt(2), "myint")

        class K:
            def __radd__(self, o):
                return "one"

        k = K()
        out = []
        for i in range(2000):
            out.append(1 + k)
        K.__radd__ = lambda self, o: "two"
        for i in range(2000):
            out.append(1 + k)
        self.assertEqual((out.count("one"), out.count("two")), (2000, 2000))


if __name__ == "__main__":
    unittest.main()
