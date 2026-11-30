"""Compiled `hash(obj)` of an instance whose class's `__hash__` is a Python
function calls it directly; the hashes, a `-1` result (`-2`), a big or
`bool` result, an `int` subclass result, a non-integer result's TypeError,
a raise, `__hash__ = None`, an enum member, a `Decimal`, a frozen
dataclass, and a method replaced later match the general call. Also
`template % obj` of a tuple subclass's instance (a namedtuple's
`__repr__`): its items are the arguments, even past an overridden
`__getitem__`."""

import collections
import dataclasses
import decimal
import enum
import unittest


class H:
    def __init__(self, n):
        self.n = n

    def __hash__(self):
        return self.n


class Big:
    def __hash__(self):
        return 2**70


class Flag:
    def __hash__(self):
        return True


class MyInt(int):
    pass


class Sub:
    def __hash__(self):
        return MyInt(7)


class Bad:
    def __hash__(self):
        return "x"


class Boom:
    def __hash__(self):
        raise KeyError("hash")


class Unhashable:
    __hash__ = None


class Color(enum.Enum):
    RED = 1


@dataclasses.dataclass(frozen=True)
class FD:
    x: int
    y: int


P = collections.namedtuple("P", "x y")


class T(tuple):
    def __getitem__(self, i):
        return "overridden"


class HashDunderDirect(unittest.TestCase):
    def test_values(self):
        objs = [H(5), H(-1), H(-2), Big(), Flag(), Sub(), FD(1, 2)]
        out = []
        for i in range(3000):
            out.append(tuple(hash(o) for o in objs))
            out.append((hash(H(i)), hash(Color.RED), hash(decimal.Decimal(i))))
        self.assertEqual(out[0], (5, -2, -2, hash(2**70), 1, 7, hash((1, 2))))
        self.assertEqual(out[7], (3, hash("RED"), hash(3)))
        self.assertEqual(out[-1][0], 2999)

    def test_errors(self):
        for i in range(1000):
            with self.assertRaises(TypeError) as cm:
                hash(Bad())
            with self.assertRaises(KeyError):
                hash(Boom())
            with self.assertRaises(TypeError) as um:
                hash(Unhashable())
        self.assertEqual(str(cm.exception), "__hash__ method should return an integer")
        self.assertEqual(str(um.exception), "unhashable type: 'Unhashable'")

    def test_replaced(self):
        class K:
            def __hash__(self):
                return 1

        k = K()
        out = []
        for i in range(2000):
            out.append(hash(k))
        K.__hash__ = lambda self: 2
        for i in range(2000):
            out.append(hash(k))
        self.assertEqual((out.count(1), out.count(2)), (2000, 2000))

    def test_percent_tuple_subclass(self):
        p, q = P(1, "a"), P(2.5, None)
        t = T((1, 2))
        out = []
        for i in range(3000):
            out.append((repr(p), repr(q), "%r-%s" % t, "(%r, %r)" % P(i, i)))
        self.assertEqual(out[3], ("P(x=1, y='a')", "P(x=2.5, y=None)", "1-2", "(3, 3)"))
        with self.assertRaises(TypeError):
            "%r" % P(1, 2)
        self.assertEqual(repr(P(H(1), [2])).startswith("P(x=<"), True)


if __name__ == "__main__":
    unittest.main()
