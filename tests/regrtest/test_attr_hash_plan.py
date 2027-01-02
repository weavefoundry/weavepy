"""A `__hash__` that returns `hash(self.a)` or `hash((self.a, self.b))`
hashes natively in sets and dicts; the result, and every case the native
step can't settle, match the Python body."""

import dataclasses
import unittest


class One:
    __slots__ = ("a",)

    def __init__(self, a):
        self.a = a

    def __eq__(self, o):
        return isinstance(o, One) and self.a == o.a

    def __hash__(self):
        return hash(self.a)


class Two:
    def __init__(self, a, b):
        self.a, self.b = a, b

    def __eq__(self, o):
        return isinstance(o, Two) and (self.a, self.b) == (o.a, o.b)

    def __hash__(self):
        return hash((self.a, self.b))


@dataclasses.dataclass(frozen=True)
class P:
    x: object
    y: object


class Prop:
    @property
    def a(self):
        return 41

    def __hash__(self):
        return hash(self.a)


class HashPlanTests(unittest.TestCase):
    def test_values_match(self):
        vals = [0, -1, 2**61, 7, "s", "", b"b", None, True, 1.5, -2.0, (1, "x"), (1, (2, 3))]
        for _ in range(50):
            for v in vals:
                self.assertEqual(hash(One(v)), hash(v))
                self.assertIn(One(v), {One(v)})
                self.assertEqual(hash(Two(v, 3)), hash((v, 3)))
                self.assertEqual(hash(P(v, v)), hash((v, v)))
        self.assertEqual(len({One(i % 5) for i in range(100)}), 5)
        self.assertEqual(len({P(i % 3, "a"): i for i in range(100)}), 3)

    def test_fallbacks(self):
        for _ in range(100):
            self.assertEqual(hash(Prop()), hash(41))
            with self.assertRaises(TypeError):
                hash(One([1]))
            with self.assertRaises(TypeError):
                {Two([1], 2)}
            nan = float("nan")
            self.assertEqual(hash(One(nan)), hash(nan))

    def test_shadowed_hash(self):
        ns = {}
        exec(
            "class S:\n"
            "    def __init__(self, a): self.a = a\n"
            "    def __hash__(self): return hash(self.a)\n",
            ns,
        )
        S = ns["S"]
        for _ in range(100):
            self.assertEqual(hash(S(5)), hash(5))
        ns["hash"] = lambda x: 12345
        for _ in range(100):
            self.assertEqual(hash(S(5)), 12345)
            self.assertEqual(len({S(1), S(2)}), 2)

    def test_attribute_changes(self):
        o = One(1)
        for i in range(200):
            o.a = i
            self.assertEqual(hash(o), hash(i))

    def test_instance_shadowing_and_missing(self):
        t = Two(1, 2)
        del t.b
        with self.assertRaises(AttributeError):
            hash(t)
        for _ in range(50):
            with self.assertRaises(AttributeError):
                {t}


if __name__ == "__main__":
    unittest.main()
