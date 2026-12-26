"""Compiled constructions of classes whose `__init__` is neither
store-only nor a leaf skip the frameless attempts; the instances, a
`super().__init__` chain, defaults, an `__init__` replaced later by a
store-only or a leaf one (and back), and a subclass that inherits it
match the general construction."""

import unittest


class Base:
    def __init__(self, x, y=0):
        self.x = x
        self.y = y


class Child(Base):
    def __init__(self, x):
        super().__init__(x, 1)
        self.z = x * 2


class Grand(Child):
    pass


class Logged:
    log = []

    def __init__(self, x, tag="t"):
        Logged.log.append(tag)
        self.x = x


class FramedInitConstructors(unittest.TestCase):
    def test_instances(self):
        out = []
        for i in range(3000):
            c = Child(i)
            g = Grand(i + 1)
            out.append((c.x, c.y, c.z, g.x, g.z, type(g).__name__))
        self.assertEqual(out[5], (5, 1, 10, 6, 12, "Grand"))
        Logged.log.clear()
        for i in range(3000):
            self.assertEqual(Logged(i).x, i)
            Logged(i, tag="u")
        self.assertEqual(Logged.log.count("t"), 3000)
        self.assertEqual(Logged.log.count("u"), 3000)

    def test_replaced_init(self):
        class K:
            def __init__(self, a):
                self.a = [a]
                self.b = len(self.a)

        def store_only(self, a):
            self.a = a

        def leafish(self, a):
            self.a = a + 1

        orig = K.__init__
        out = []
        for phase, init in enumerate((orig, store_only, leafish, orig)):
            K.__init__ = init
            for i in range(2000):
                out.append(K(i).a)
        self.assertEqual(out[1], [1])
        self.assertEqual(out[2001], 1)
        self.assertEqual(out[4001], 2)
        self.assertEqual(out[6001], [1])


if __name__ == "__main__":
    unittest.main()
