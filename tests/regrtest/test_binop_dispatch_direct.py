"""Binary operators reached outside compiled code (`sum()`, `functools.reduce`,
`operator.add`) on instances whose class defines both the forward and the
reflected method: two instances of one class run only the forward method
(its `NotImplemented` a TypeError, never the reflected one), a number on
the left runs the instance's reflected method, an instance over a scalar
runs its forward method, and the results, errors and methods replaced
later match the general operator."""

import functools
import operator
import unittest


class N:
    calls = []

    def __init__(self, v):
        self.v = v

    def __add__(self, o):
        N.calls.append("add")
        if isinstance(o, N):
            return N(self.v + o.v)
        if isinstance(o, int):
            return N(self.v + o)
        return NotImplemented

    def __radd__(self, o):
        N.calls.append("radd")
        return N(self.v + o)

    def __sub__(self, o):
        return NotImplemented

    def __rsub__(self, o):
        N.calls.append("rsub")
        return "rsub"


class BinopDispatchDirect(unittest.TestCase):
    def test_sum_and_reduce(self):
        objs = [N(i) for i in range(10)]
        for i in range(500):
            N.calls.clear()
            r = sum(objs, 0)
        self.assertEqual(r.v, 45)
        self.assertEqual(N.calls[0], "radd")
        self.assertEqual(N.calls[1:], ["add"] * 9)
        self.assertEqual(functools.reduce(operator.add, objs).v, 45)
        self.assertEqual(operator.add(N(1), 5).v, 6)
        self.assertEqual(operator.add(5, N(1)).v, 6)

    def test_errors(self):
        for i in range(500):
            N.calls.clear()
            with self.assertRaises(TypeError) as cm:
                operator.sub(N(1), N(2))
            self.assertEqual(N.calls, [])
            with self.assertRaises(TypeError) as am:
                operator.add(N(1), "s")
        self.assertEqual(str(cm.exception), "unsupported operand type(s) for -: 'N' and 'N'")
        self.assertEqual(str(am.exception), "unsupported operand type(s) for +: 'N' and 'str'")
        self.assertEqual(operator.sub(3, N(1)), "rsub")

    def test_builtin_subclass(self):
        class Evil(int):
            def __add__(self, other):
                return NotImplemented

        e = Evil(5)
        out = []
        for i in range(2000):
            out.append((e + 1, operator.add(e, 1), sum([e, e], 0)))
        self.assertEqual(out[-1], (6, 6, 10))
        with self.assertRaises(TypeError):
            operator.add(e, e)

    def test_replaced(self):
        class K:
            def __add__(self, o):
                return 1

        out = []
        for i in range(1000):
            out.append(operator.add(K(), K()))
        K.__add__ = lambda self, o: 2
        for i in range(1000):
            out.append(operator.add(K(), K()))
        self.assertEqual((out.count(1), out.count(2)), (1000, 1000))


if __name__ == "__main__":
    unittest.main()
