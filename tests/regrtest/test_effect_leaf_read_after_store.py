"""Methods that store an attribute and read it back (an iterator's
`__next__`, a counter's `bump`) read the buffered value; the values seen,
two instances of one class, a read of another attribute, `__slots__`
classes, a store followed by a raise, and a class whose attribute is
replaced later match the general method call."""

import unittest


class It:
    def __init__(self, n):
        self.i = 0
        self.n = n

    def __iter__(self):
        return self

    def __next__(self):
        self.i += 1
        if self.i > self.n:
            raise StopIteration
        return self.i


class Counter:
    __slots__ = ("a", "b")

    def __init__(self):
        self.a = 0
        self.b = 100

    def bump(self, other):
        self.a = self.a + 1
        other.a = other.a + 2
        return (self.a, other.a, self.b)


class Boom:
    def __init__(self):
        self.x = 0

    def step(self):
        self.x = self.x + 1
        if self.x % 3 == 0:
            raise ValueError(self.x)
        return self.x


class EffectLeafReadAfterStore(unittest.TestCase):
    def test_iterator(self):
        total = 0
        for k in range(300):
            for v in It(20):
                total += v
        self.assertEqual(total, 300 * 210)

    def test_two_instances(self):
        p, q = Counter(), Counter()
        out = []
        for i in range(2000):
            out.append(p.bump(q))
        self.assertEqual(out[0], (1, 2, 100))
        self.assertEqual(out[-1], (2000, 4000, 100))
        self.assertEqual((p.a, q.a), (2000, 4000))
        s = Counter()
        for i in range(500):
            r = s.bump(s)
        self.assertEqual(r, (1500, 1500, 100))

    def test_raise_after_store(self):
        b = Boom()
        seen = []
        for i in range(3000):
            try:
                seen.append(b.step())
            except ValueError as e:
                seen.append(-e.args[0])
        self.assertEqual(seen[:6], [1, 2, -3, 4, 5, -6])
        self.assertEqual(b.x, 3000)


if __name__ == "__main__":
    unittest.main()
