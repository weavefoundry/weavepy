"""WeakKeyDictionary stores and WeakKeyDictionary and WeakSet membership
tests in hot loops: replacing a value, new keys,
keys with their own __hash__ and __eq__, a subclass overriding
__setitem__, and entries leaving when their keys die."""

import gc
import unittest
import weakref

N = 300


class K:
    pass


class HK:
    def __init__(self, v):
        self.v = v

    def __hash__(self):
        return hash(self.v)

    def __eq__(self, other):
        return isinstance(other, HK) and other.v == self.v


class Logged(weakref.WeakKeyDictionary):
    def __setitem__(self, key, value):
        self.log.append(value)
        super().__setitem__(key, value)


class StoreTest(unittest.TestCase):
    def test_replace_value(self):
        d = weakref.WeakKeyDictionary()
        k = K()
        for i in range(N):
            d[k] = i
        self.assertEqual(d[k], N - 1)
        self.assertEqual(len(d), 1)

    def test_new_keys_and_death(self):
        d = weakref.WeakKeyDictionary()
        keep = []
        for i in range(N):
            k = K()
            d[k] = i
            if i % 2:
                keep.append(k)
            del k
        gc.collect()
        self.assertEqual(len(d), len(keep))
        self.assertEqual(sorted(d.values()), list(range(1, N, 2)))

    def test_hashed_keys(self):
        d = weakref.WeakKeyDictionary()
        a, b = HK(1), HK(1)
        for i in range(N):
            d[a] = i
            d[b] = -i
        self.assertEqual(len(d), 1)
        self.assertEqual(d[a], -(N - 1))

    def test_subclass(self):
        d = Logged()
        d.log = []
        k = K()
        for i in range(N):
            d[k] = i
        self.assertEqual(len(d.log), N)
        self.assertEqual(d[k], N - 1)

    def test_membership(self):
        d = weakref.WeakKeyDictionary()
        ws = weakref.WeakSet()
        a, b = K(), K()
        h1, h2 = HK(1), HK(1)
        d[a] = 1
        d[h1] = 2
        ws.add(a)
        ws.add(h1)
        for _ in range(N):
            self.assertIn(a, d)
            self.assertNotIn(b, d)
            self.assertIn(h2, d)
            self.assertIn(a, ws)
            self.assertNotIn(b, ws)
            self.assertIn(h2, ws)
            self.assertFalse(1 in d)
            self.assertFalse([] in ws)

    def test_unhashable_and_unreferenceable(self):
        d = weakref.WeakKeyDictionary()
        for _ in range(N // 3):
            with self.assertRaises(TypeError):
                d[1] = 2
            with self.assertRaises(TypeError):
                d[[]] = 2


if __name__ == "__main__":
    unittest.main()
