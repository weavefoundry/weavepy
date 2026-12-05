"""`OrderedDict(d)` of an exact dict, and `list()` of deques and odicts.

The exact class copies a dict whose keys hash natively as whole tables;
the order, the values, later order operations, independence from the
source and keys that run code must all stay as `__init__`'s stores leave
them. `list(od)` and `list(deque)` remember per class whether `__iter__`
is native; a class changed afterward must be asked again.
"""

import unittest
from collections import OrderedDict, deque


class Key:
    def __init__(self, n):
        self.n = n

    def __hash__(self):
        return hash(self.n)

    def __eq__(self, other):
        return isinstance(other, Key) and other.n == self.n

    def __repr__(self):
        return f"Key({self.n})"


class FromDictTests(unittest.TestCase):
    def test_order_values_and_independence(self):
        src = {"b": 1, "a": 2, 3: [4], (5, 6): None, 7.5: "x", b"z": 0}
        for _ in range(300):
            od = OrderedDict(src)
            self.assertEqual(list(od.items()), list(src.items()))
            self.assertIs(od[3], src[3])
            self.assertEqual(od, src)
        src["new"] = 1
        del src["b"]
        self.assertEqual(list(od), ["b", "a", 3, (5, 6), 7.5, b"z"])
        od["c"] = 9
        self.assertNotIn("c", src)

    def test_order_operations_after(self):
        od = OrderedDict({"a": 1, "b": 2, "c": 3, "d": 4})
        od.move_to_end("a")
        od.move_to_end("d", last=False)
        self.assertEqual(list(od), ["d", "b", "c", "a"])
        self.assertEqual(list(reversed(od)), ["a", "c", "b", "d"])
        del od["b"]
        self.assertEqual(od.popitem(), ("a", 1))
        self.assertEqual(od.popitem(last=False), ("d", 4))
        self.assertEqual(list(od.items()), [("c", 3)])
        self.assertNotEqual(OrderedDict({"x": 1, "y": 2}), OrderedDict({"y": 2, "x": 1}))
        self.assertEqual(OrderedDict({"x": 1, "y": 2}), {"y": 2, "x": 1})

    def test_keys_that_run_code(self):
        src = {Key(1): "a", "s": "b", Key(2): "c"}
        od = OrderedDict(src)
        self.assertEqual(list(od.values()), ["a", "b", "c"])
        self.assertEqual(od[Key(2)], "c")
        od.move_to_end(Key(1))
        self.assertEqual(list(od.values()), ["b", "c", "a"])

    def test_empty_and_subclass(self):
        self.assertEqual(list(OrderedDict({})), [])

        class Sub(OrderedDict):
            def __setitem__(self, key, value):
                super().__setitem__(key, value * 2)

        sub = Sub({"a": 1, "b": 2})
        self.assertIs(type(sub), Sub)
        self.assertEqual(list(sub.items()), [("a", 2), ("b", 4)])

    def test_fromkeys_then_list(self):
        words = "the quick brown fox jumps over the lazy dog".split()
        for _ in range(300):
            self.assertEqual(
                list(OrderedDict.fromkeys(words)),
                ["the", "quick", "brown", "fox", "jumps", "over", "lazy", "dog"],
            )


class ListOfDequeAndOdictTests(unittest.TestCase):
    def test_alternating(self):
        d = deque([1, 2, 3])
        od = OrderedDict.fromkeys("abc")
        for _ in range(300):
            self.assertEqual(list(d), [1, 2, 3])
            self.assertEqual(list(od), ["a", "b", "c"])
            self.assertEqual(sum(d), 6)

    def test_class_changed_later(self):
        class D(deque):
            pass

        class O(OrderedDict):
            pass

        d = D([1, 2, 3])
        o = O.fromkeys("xy")
        for _ in range(50):
            self.assertEqual(list(d), [1, 2, 3])
            self.assertEqual(list(o), ["x", "y"])
        D.__iter__ = lambda self: iter([9])
        O.__iter__ = lambda self: iter(["z"])
        self.assertEqual(list(d), [9])
        self.assertEqual(list(o), ["z"])
        self.assertEqual(sorted(d), [9])
        del D.__iter__
        del O.__iter__
        self.assertEqual(list(d), [1, 2, 3])
        self.assertEqual(list(o), ["x", "y"])


if __name__ == "__main__":
    unittest.main()
