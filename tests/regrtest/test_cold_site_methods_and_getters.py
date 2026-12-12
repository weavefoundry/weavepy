"""Static and class methods read through an instance, plain methods and
property getters with expression bodies, in one long loop that starts
before its code's sites are warm, then with the class changed."""

import unittest

N = 3000


def make():
    class K:
        base = 10

        def __init__(self, v):
            self.v = v
            self.w = 2

        @staticmethod
        def sm(x):
            return x + 1

        @classmethod
        def cm(cls, x):
            return cls.base + x

        def m(self, x):
            return self.v + x

        @property
        def total(self):
            return self.v + self.w

        @property
        def maybe(self):
            return self.v if self.v > 1 else None

    return K


class ColdSites(unittest.TestCase):
    def test_static_and_class(self):
        K = make()
        k = K(3)
        t = 0
        for i in range(N):
            t += k.sm(i) + k.cm(1) + K.cm(2) + K.sm(0)
        self.assertEqual(t, sum(range(N)) + N + 11 * N + 12 * N + N)

    def test_rebinding_after_warm(self):
        K = make()
        k = K(3)
        for i in range(N):
            self.assertEqual(k.sm(1), 2)
        K.sm = staticmethod(lambda x: -x)
        self.assertEqual(k.sm(1), -1)
        K.sm = classmethod(lambda cls, x: cls.base)
        self.assertEqual(k.sm(1), 10)
        k.__dict__["sm"] = lambda x: "own"
        self.assertEqual(k.sm(1), "own")

    def test_subclass_classmethod(self):
        K = make()

        class L(K):
            base = 100

        objs = [K(1), L(1)] * (N // 2)
        self.assertEqual(sum(o.cm(0) for o in objs), (10 + 100) * (N // 2))

    def test_plain_methods(self):
        K = make()
        k = K(3)
        t = 0
        for i in range(N):
            t += k.m(i)
        self.assertEqual(t, 3 * N + sum(range(N)))

    def test_expression_getters(self):
        K = make()
        a, b = K(1), K(5)
        t = 0
        nones = 0
        for i in range(N):
            a.v = i % 3
            t += a.total + b.total
            nones += a.maybe is None
        self.assertEqual(t, sum(i % 3 + 2 for i in range(N)) + 7 * N)
        self.assertEqual(nones, sum(1 for i in range(N) if i % 3 <= 1))

    def test_getter_raises(self):
        K = make()
        k = K(1)
        for _ in range(N):
            k.total
        k.w = "x"
        with self.assertRaises(TypeError):
            k.total
        del k.w
        with self.assertRaises(AttributeError):
            k.total


if __name__ == "__main__":
    unittest.main()
