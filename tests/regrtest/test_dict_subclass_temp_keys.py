"""Subscripts of dict subclasses (`defaultdict`, `OrderedDict`,
`Counter`, plain subclasses) by keys the subscript holds alone
(`d[w + "x"]`, `d[(a, b)]`) and by tuple keys: reads, misses, stores
and augmented assignments match the general paths, overridden methods
still run, and the keys' reference counts come out even."""

import collections
import sys
import unittest
from collections import Counter, OrderedDict, defaultdict

N = 400


class Shout(dict):
    def __getitem__(self, key):
        return "shout:" + str(dict.__getitem__(self, key))


class Logged(dict):
    def __init__(self, *a):
        super().__init__(*a)
        self.sets = []

    def __setitem__(self, key, value):
        self.sets.append(key)
        dict.__setitem__(self, key, value)


class Filled(dict):
    def __missing__(self, key):
        return ("missing", key)


class Plain(dict):
    pass


class HashKey:
    def __init__(self, v):
        self.v = v

    def __hash__(self):
        return hash(self.v)

    def __eq__(self, other):
        return isinstance(other, HashKey) and self.v == other.v


class TempKeyTests(unittest.TestCase):
    def test_defaultdict_reads_and_misses(self):
        words = ["alpha", "beta", "gamma", "alpha", "beta", "alpha"]
        for _ in range(N):
            g = defaultdict(list)
            for w in words:
                g[w + "!"].append(w)
            self.assertEqual({k: len(v) for k, v in g.items()}, {"alpha!": 3, "beta!": 2, "gamma!": 1})
            t = defaultdict(list)
            for i, w in enumerate(words):
                t[(len(w), w[0])].append(i)
            self.assertEqual(t[(5, "a")], [0, 3, 5])
            self.assertEqual(list(t), [(5, "a"), (4, "b"), (5, "g")])
            c = defaultdict(int)
            for w in words:
                c[w.upper()] += 1
                c[(w, 1)] += 2
            self.assertEqual(c["ALPHA"], 3)
            self.assertEqual(c[("beta", 1)], 4)

    def test_defaultdict_factories(self):
        for _ in range(N // 4):
            d = defaultdict(lambda: "made")
            self.assertEqual(d[("k", 1)], "made")
            self.assertEqual(d["k" + str(1)], "made")
            self.assertEqual(len(d), 2)
            none = defaultdict()
            with self.assertRaises(KeyError):
                none[("k", 2)]
            with self.assertRaises(KeyError):
                none["k" + str(2)]
            self.assertEqual(len(none), 0)
            s = defaultdict(set)
            s[(1, 2)].add(3)
            s[(1, 2)].add(4)
            self.assertEqual(s, {(1, 2): {3, 4}})
            nested = defaultdict(dict)
            nested["a" + "b"][(1,)] = 2
            self.assertEqual(nested, {"ab": {(1,): 2}})

    def test_ordered_dict_and_counter(self):
        for _ in range(N):
            od = OrderedDict()
            for i in range(6):
                od[(i % 3, "k")] = i
                od["s" + str(i % 2)] = i
            self.assertEqual(list(od), [(0, "k"), "s0", (1, "k"), "s1", (2, "k")])
            self.assertEqual(od[(2, "k")], 5)
            self.assertEqual(od["s" + "1"], 5)
            with self.assertRaises(KeyError):
                od[(9, "k")]
            c = Counter()
            for ch in "abracadabra":
                c[ch + ch] += 1
                c[(ch,)] += 1
            self.assertEqual(c["aa"], 5)
            self.assertEqual(c[("b",)], 2)
            self.assertEqual(c[("zz",)], 0)
            self.assertNotIn(("zz",), c)

    def test_plain_subclass(self):
        for _ in range(N):
            p = Plain()
            for i in range(5):
                p[(i, i)] = i
                p["k" + str(i)] = -i
            self.assertEqual(p[(3, 3)], 3)
            self.assertEqual(p["k" + str(4)], -4)
            p[(3, 3)] += 10
            self.assertEqual(p[(3, 3)], 13)
            with self.assertRaises(KeyError):
                p[(7, 7)]
            with self.assertRaises(KeyError):
                p["k" + "9"]
            self.assertEqual(len(p), 10)

    def test_overrides_still_run(self):
        for _ in range(N):
            s = Shout({(1, 2): "v", "ab": "w"})
            self.assertEqual(s[(1, 2)], "shout:v")
            self.assertEqual(s["a" + "b"], "shout:w")
            lg = Logged()
            lg[(1, 2)] = 3
            lg["a" + "b"] = 4
            self.assertEqual(lg.sets, [(1, 2), "ab"])
            self.assertEqual(dict(lg), {(1, 2): 3, "ab": 4})
            f = Filled({(1,): "x"})
            self.assertEqual(f[(1,)], "x")
            self.assertEqual(f[(2,)], ("missing", (2,)))
            self.assertEqual(f["a" + "b"], ("missing", "ab"))
            self.assertEqual(len(f), 1)

    def test_keys_with_python_hash(self):
        for _ in range(N // 4):
            d = defaultdict(list)
            d[HashKey(1)].append("a")
            d[HashKey(1)].append("b")
            d[(HashKey(2), 0)].append("c")
            self.assertEqual(d[HashKey(1)], ["a", "b"])
            self.assertEqual(d[(HashKey(2), 0)], ["c"])
            self.assertEqual(len(d), 2)

    def test_unhashable_keys_raise(self):
        d = defaultdict(list)
        for _ in range(20):
            with self.assertRaises(TypeError):
                d[[1, 2]]
            with self.assertRaises(TypeError):
                d[([1], 2)] = 1
            with self.assertRaises(TypeError):
                d[{1: 2}].append(1)
        self.assertEqual(len(d), 0)

    def test_reference_counts(self):
        class Part:
            pass

        key_part = Part()
        value = object()
        d = defaultdict(lambda: value)
        od = OrderedDict()
        before = (sys.getrefcount(key_part), sys.getrefcount(value))
        for _ in range(N):
            d[(key_part, 1)]
            d[(key_part, 2)] = value
            od[(key_part, 3)] = value
            od[(key_part, 3)]
            d[(key_part, 1)] is value
        mid = (sys.getrefcount(key_part), sys.getrefcount(value))
        # One tuple per distinct key holds the part; each entry the value.
        self.assertEqual(mid[0] - before[0], 3)
        self.assertEqual(mid[1] - before[1], 3)
        d.clear()
        od.clear()
        self.assertEqual((sys.getrefcount(key_part), sys.getrefcount(value)), before)

    def test_store_displaces_values(self):
        for _ in range(N):
            d = defaultdict(list)
            first = ["first"]
            d[("k", 0)] = first
            d[("k", 0)] = ["second"]
            self.assertEqual(d[("k", 0)], ["second"])
            self.assertEqual(first, ["first"])
            d["x" + "y"] = first
            d["x" + "y"] = None
            self.assertIsNone(d["xy"])


if __name__ == "__main__":
    unittest.main()
