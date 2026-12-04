"""A dict subclass's instance merged into a dict (`dict(x)`, `dict(x, k=v)`,
`{**x}`, `f(**x)`, `d.update(x)`, `Sub(x)`) is read from its table when its
class keeps dict's `__iter__`, whatever its own `keys` and `__getitem__`, as
CPython's `dict_merge` reads it; with its own `__iter__` it's read through
`keys()` and `__getitem__`."""

import unittest

N = 300


class OwnKeys(dict):
    def keys(self):
        return ["a"]


class OwnKeysAndIter(dict):
    def keys(self):
        return ["a"]

    def __iter__(self):
        return iter(["a"])


class OwnGetitem(dict):
    def __getitem__(self, key):
        return 99


class Reversed(dict):
    def keys(self):
        return reversed(list(dict.keys(self)))

    __iter__ = keys


def kw(**k):
    return k


class DictSubclassMergeTests(unittest.TestCase):
    def merges(self, x):
        d = {}
        d.update(x)
        return [dict(x), dict(x, z=0), {**x}, kw(**x), d, OwnKeys(x)]

    def test_table_read(self):
        for cls in (OwnKeys, OwnGetitem):
            x = cls(a=1, b=2)
            for _ in range(N):
                got = self.merges(x)
                self.assertEqual(got[:5], [{"a": 1, "b": 2}, {"a": 1, "b": 2, "z": 0},
                                           {"a": 1, "b": 2}, {"a": 1, "b": 2}, {"a": 1, "b": 2}])
                self.assertEqual(dict.items(got[5]), {"a": 1, "b": 2}.items())
                self.assertEqual([type(g) for g in got[:5]], [dict] * 5)

    def test_own_iter_reads_keys(self):
        x = OwnKeysAndIter(a=1, b=2)
        for _ in range(N):
            got = self.merges(x)
            self.assertEqual(got[:5], [{"a": 1}, {"a": 1, "z": 0}, {"a": 1}, {"a": 1}, {"a": 1}])
        x = Reversed([("a", 1), ("b", 2), ("c", 3)])
        for _ in range(N):
            self.assertEqual(list(dict(x).items()), [("c", 3), ("b", 2), ("a", 1)])
            self.assertEqual(list({**x}), ["c", "b", "a"])

    def test_plain_subclass(self):
        class Plain(dict):
            pass
        x = Plain(a=1, b=2)
        for _ in range(N):
            self.assertEqual(self.merges(x)[:5], [{"a": 1, "b": 2}, {"a": 1, "b": 2, "z": 0},
                                                  {"a": 1, "b": 2}, {"a": 1, "b": 2},
                                                  {"a": 1, "b": 2}])

    def test_duplicate_keyword(self):
        x = OwnKeys(a=1)
        with self.assertRaises(TypeError):
            kw(a=0, **x)


if __name__ == "__main__":
    unittest.main()
