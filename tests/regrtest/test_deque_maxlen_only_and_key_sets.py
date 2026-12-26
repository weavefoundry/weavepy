"""`deque(maxlen=m)` with no iterable, keywords out of order, and
set() of a dict's keys view, in loops long enough to compile."""

import collections
import unittest

N = 300


class MaxlenOnly(unittest.TestCase):
    def test_bounds(self):
        for _ in range(N):
            d = collections.deque(maxlen=3)
            self.assertEqual(d.maxlen, 3)
            self.assertEqual(len(d), 0)
            d.extend((1, 2, 3, 4))
            self.assertEqual(list(d), [2, 3, 4])
            self.assertIsNone(collections.deque(maxlen=None).maxlen)
            self.assertEqual(collections.deque(maxlen=0).maxlen, 0)

    def test_out_of_order(self):
        for _ in range(N):
            d = collections.deque(maxlen=2, iterable=[1, 2, 3])
            self.assertEqual(list(d), [2, 3])
            self.assertEqual(d.maxlen, 2)

    def test_errors(self):
        for _ in range(3):
            with self.assertRaises(ValueError):
                collections.deque(maxlen=-1)
            with self.assertRaises(TypeError):
                collections.deque(maxlen=1.5)
            with self.assertRaises(TypeError):
                collections.deque([1], iterable=[2])
            with self.assertRaises(TypeError):
                collections.deque(maxlen=1, size=2)

    def test_bool_maxlen(self):
        for _ in range(N):
            d = collections.deque(maxlen=True)
            d.append(1)
            d.append(2)
            self.assertEqual(list(d), [2])

    def test_subclass(self):
        class D(collections.deque):
            def __init__(self, iterable=(), maxlen=None):
                super().__init__(iterable, maxlen)
                self.made = True

        for _ in range(N):
            d = D(maxlen=4)
            self.assertTrue(d.made)
            self.assertEqual(d.maxlen, 4)
            self.assertIs(type(d), D)


class KeysViewSets(unittest.TestCase):
    def test_contents(self):
        d = {i: str(i) for i in range(20)}
        for _ in range(N):
            self.assertEqual(set(d.keys()), set(range(20)))
            self.assertEqual(frozenset(d.keys()), frozenset(range(20)))
            self.assertEqual(set({}.keys()), set())

    def test_order_matches_dict(self):
        d = {"b": 1, "a": 2, 3.5: 3, (1, 2): 4}
        for _ in range(N):
            self.assertEqual(list(set(d.keys())), list(set(d)))

    def test_independent(self):
        d = {1: 1, 2: 2}
        s = set(d.keys())
        s.add(3)
        d[4] = 4
        self.assertEqual(s, {1, 2, 3})

    def test_subclass_dict(self):
        class M(dict):
            def __iter__(self):
                return iter(["x"])

            def keys(self):
                return super().keys()

        m = M(a=1, b=2)
        for _ in range(N):
            self.assertEqual(set(m.keys()), {"a", "b"})
            self.assertEqual(set(m), {"x"})


if __name__ == "__main__":
    unittest.main()
