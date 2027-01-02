"""`type(x)` in a hot loop reads the argument's class off the borrowed
operand; the classes of ints, big ints, floats, strings, None, booleans,
containers, instances (a `__class__` override doesn't change it),
classes, and a shadowed or rebound `type` match the general call."""

import unittest


class C:
    pass


class Liar:
    @property
    def __class__(self):
        return int


class Meta(type):
    pass


class M(metaclass=Meta):
    pass


class Tier2TypeOf(unittest.TestCase):
    def test_classes(self):
        vals = [3, 2**70, 1.5, "s", None, True, (1,), [1], {1: 2}, {1}, C(), Liar(), C, M, b"b"]
        want = [type(v).__name__ for v in vals]
        for _ in range(300):
            got = []
            for v in vals:
                got.append(type(v).__name__)
            self.assertEqual(got, want)
        self.assertEqual(want[-5:], ["C", "Liar", "type", "Meta", "bytes"])
        n = 0
        for i in range(20000):
            if type(i) is int:
                n += 1
            if type(i * 0.5) is float:
                n += 1
        self.assertEqual(n, 40000)

    def test_shadowed(self):
        def type(x):
            return "mine"

        out = set()
        for i in range(5000):
            out.add(type(i))
        self.assertEqual(out, {"mine"})
        g = globals()
        g["type"] = lambda x: "global"
        try:
            out = set()
            for i in range(5000):
                out.add(probe(i))
            self.assertEqual(out, {"global"})
        finally:
            del g["type"]
        self.assertEqual({probe(i) for i in range(5000)}, {int})


def probe(i):
    return type(i)


if __name__ == "__main__":
    unittest.main()
