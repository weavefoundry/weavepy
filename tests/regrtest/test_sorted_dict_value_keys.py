"""`sorted(xs, key=d.__getitem__)` and `key=d.get` of an exact dict, whose
keys are read under one view of the table, keep CPython's results: ties in
order, `get` misses as `None`, `__getitem__` misses raising `KeyError`,
keys whose lookup runs `__eq__`, and subclasses."""

import unittest

N = 2000


class Key:
    calls = 0

    def __init__(self, v):
        self.v = v

    def __hash__(self):
        return hash(self.v)

    def __eq__(self, other):
        Key.calls += 1
        return isinstance(other, Key) and self.v == other.v


class Missing(dict):
    def __missing__(self, key):
        return -1


class SortedDictValueKeysTests(unittest.TestCase):
    def test_getitem_and_get(self):
        d = {"pear": 3, "fig": 1, "apple": 3, "kiwi": 2, 7: 0}
        for _ in range(N):
            self.assertEqual(sorted(d, key=d.__getitem__), [7, "fig", "kiwi", "pear", "apple"])
            self.assertEqual(sorted(d, key=d.get, reverse=True), ["pear", "apple", "kiwi", "fig", 7])
            self.assertEqual(max(d, key=d.get), "pear")
            self.assertEqual(sorted(["kiwi", "fig"], key=d.get), ["fig", "kiwi"])
            self.assertEqual([*d], ["pear", "fig", "apple", "kiwi", 7])

    def test_misses(self):
        d = {"a": 2, "b": 1}
        for _ in range(N // 10):
            with self.assertRaises(TypeError):
                # (`None` from a miss doesn't order against ints.)
                sorted(["a", "zz", "b"], key=d.get)
            self.assertEqual(sorted(["zz"], key=d.get), ["zz"])
            with self.assertRaises(KeyError) as cm:
                sorted(["a", "zz"], key=d.__getitem__)
            self.assertEqual(cm.exception.args, ("zz",))
            with self.assertRaises(TypeError):
                sorted([[1]], key=d.get)

    def test_other_keys_and_subclasses(self):
        k1, k2 = Key(1), Key(2)
        d = {k1: 5, k2: 4}
        Key.calls = 0
        for _ in range(N // 10):
            self.assertEqual(sorted([Key(1), Key(2)], key=d.__getitem__)[0].v, 2)
        self.assertGreater(Key.calls, 0)
        m = Missing(a=1, b=0)
        for _ in range(N // 10):
            self.assertEqual(sorted(["a", "b", "c"], key=m.__getitem__), ["c", "b", "a"])
        f = {1.0: 1, 2: 0, (1, 2): 2}
        for _ in range(N // 10):
            self.assertEqual(sorted([1, 2, (1, 2)], key=f.__getitem__), [2, 1, (1, 2)])


if __name__ == "__main__":
    unittest.main()
