"""Dict displays whose keys are instances, in hot loops.

The frame JIT builds `{k: v}` itself when each instance key's `__hash__`
is a pure leaf and no two keys' hashes agree. Equal keys, keys whose
hashes collide, a key equal to a `str` key, a hash of `-1`, a raising or
unhashable key, and a `__hash__` that isn't a leaf must all build what
the general path builds.
"""

import dataclasses
import unittest


@dataclasses.dataclass(frozen=True)
class FZ:
    a: int
    b: int = 0


class Same:
    def __init__(self, a):
        self.a = a

    def __hash__(self):
        return 7

    def __eq__(self, o):
        return isinstance(o, Same) and self.a == o.a


class LikeStr:
    def __hash__(self):
        return hash("x")

    def __eq__(self, o):
        return o == "x"


class MinusOne:
    def __hash__(self):
        return -1


class Raises:
    def __hash__(self):
        raise ValueError("no hash")


class Unhashable:
    __hash__ = None


class Counting:
    calls = 0

    def __init__(self, a):
        self.a = a

    def __hash__(self):
        Counting.calls += 1
        return self.a

    def __eq__(self, o):
        return isinstance(o, Counting) and self.a == o.a


class DictDisplayInstanceKeys(unittest.TestCase):
    def test_frozen_dataclass_keys(self):
        for i in range(3000):
            d = {FZ(i % 7): i, FZ(-1): "x"}
            self.assertEqual(d[FZ(i % 7)], i)
            self.assertEqual(len(d), 2)
        self.assertEqual(list({FZ(1): 1, FZ(2): 2}), [FZ(1), FZ(2)])

    def test_equal_keys(self):
        for i in range(2000):
            first = FZ(i)
            d = {first: "a", FZ(i): "b"}
            self.assertEqual(len(d), 1)
            self.assertIs(next(iter(d)), first)
            self.assertEqual(d[first], "b")

    def test_colliding_hashes(self):
        for i in range(2000):
            d = {Same(1): 1, Same(2): 2, Same(1): 3}
            self.assertEqual(len(d), 2)
            self.assertEqual(d[Same(1)], 3)
            self.assertEqual(d[Same(2)], 2)

    def test_key_equal_to_a_str_key(self):
        for _ in range(2000):
            d = {"x": 1, LikeStr(): 2}
            self.assertEqual(d, {"x": 2})
            self.assertIs(type(next(iter(d))), str)

    def test_minus_one(self):
        k = MinusOne()
        for _ in range(2000):
            d = {k: 1}
            self.assertEqual(hash(k), -2)
            self.assertEqual(d[k], 1)

    def test_raising_and_unhashable(self):
        for _ in range(500):
            with self.assertRaises(ValueError):
                {Raises(): 1}
            with self.assertRaises(TypeError):
                {Unhashable(): 1}
            with self.assertRaises(TypeError):
                {FZ(1): 1, Unhashable(): 2}

    def test_hash_called_once_per_key(self):
        Counting.calls = 0
        for i in range(3000):
            {Counting(i): 1, Counting(i + 1): 2}
        self.assertEqual(Counting.calls, 6000)

    def test_mixed_with_scalars(self):
        for i in range(2000):
            d = {1: "int", "s": "str", FZ(i): "fz"}
            self.assertEqual(d[1], "int")
            self.assertEqual(d["s"], "str")
            self.assertEqual(d[FZ(i)], "fz")
            self.assertEqual(list(d), [1, "s", FZ(i)])


if __name__ == "__main__":
    unittest.main()
