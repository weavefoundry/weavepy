"""`dict(d, k=v)` of an exact dict, which copies its table once and puts
each keyword in by name, keeps CPython's results: new and replaced keys,
key order, non-string keys beside the names, keys whose `__eq__` runs,
subclasses and other first arguments, and a fresh, independent result."""

import unittest

N = 3000


class Key:
    """Hashes like the string `name` and equals it, counting comparisons."""

    calls = 0

    def __init__(self, name):
        self.name = name

    def __hash__(self):
        return hash(self.name)

    def __eq__(self, other):
        Key.calls += 1
        return other == self.name


class D(dict):
    def keys(self):
        return ["a"]


class DictCopyWithKeywordsTests(unittest.TestCase):
    def test_new_and_replaced(self):
        src = {"a": 1, "b": 2}
        for _ in range(N):
            r = dict(src, c=3)
            self.assertEqual(r, {"a": 1, "b": 2, "c": 3})
            self.assertEqual(list(r), ["a", "b", "c"])
            r = dict(src, a=9)
            self.assertEqual(r, {"a": 9, "b": 2})
            self.assertEqual(list(r), ["a", "b"])
            r = dict(src, b=5, z=0, a=7)
            self.assertEqual(list(r.items()), [("a", 7), ("b", 5), ("z", 0)])
            self.assertEqual(dict({}, x=1), {"x": 1})
        self.assertEqual(src, {"a": 1, "b": 2})

    def test_fresh_result(self):
        src = {"a": [1]}
        for _ in range(N):
            r = dict(src, b=2)
            self.assertIsNot(r, src)
            self.assertIs(type(r), dict)
            r["a"] = 0
            del r["b"]
            self.assertEqual(src, {"a": [1]})
            self.assertIs(dict(src, b=2)["a"], src["a"])

    def test_other_keys(self):
        src = {1: "one", (2, 3): "t", None: 0, "s": "str"}
        for _ in range(N):
            r = dict(src, s="S", n=1)
            self.assertEqual(r, {1: "one", (2, 3): "t", None: 0, "s": "S", "n": 1})
        Key.calls = 0
        k = Key("a")
        src = {k: 1}
        for _ in range(N // 10):
            r = dict(src, a=2)
            self.assertEqual(len(r), 1)
            self.assertIs(next(iter(r)), k)
            self.assertEqual(r[k], 2)
        self.assertGreater(Key.calls, 0)

    def test_other_first_arguments(self):
        for _ in range(N // 10):
            # (A dict subclass that keeps dict's iteration is merged from
            # its table, its own keys() unread, as CPython merges it.)
            self.assertEqual(dict(D(a=1, b=2), c=3), {"a": 1, "b": 2, "c": 3})
            self.assertEqual(dict([("a", 1)], b=2), {"a": 1, "b": 2})
            self.assertEqual(dict(zip("ab", (1, 2)), a=0), {"a": 0, "b": 2})
            self.assertEqual(dict(a=1, b=2), {"a": 1, "b": 2})
        with self.assertRaises(TypeError):
            dict({}, {}, a=1)
        with self.assertRaises(TypeError):
            dict(1, a=1)


if __name__ == "__main__":
    unittest.main()
