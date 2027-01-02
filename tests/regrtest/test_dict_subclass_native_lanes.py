"""Dict subclasses (`defaultdict`, `Counter`, `OrderedDict`, plain
subclasses): `for` loops, `list()` and `sorted()`, `==`, `copy()`,
construction from another mapping, `dict(od)` and `key=d.get` take
native lanes that match the general paths, keep each class's order and
factory, see changes made under a loop, and leave overridden `__iter__`
and `__eq__` in charge."""

import collections
import unittest
from collections import Counter, OrderedDict, defaultdict

N = 300


class Plain(dict):
    pass


class Doubled(dict):
    def __iter__(self):
        for k in dict.__iter__(self):
            yield k
            yield k


class NeverEqual(dict):
    def __eq__(self, other):
        return False

    __hash__ = None


class Val:
    def __init__(self, v):
        self.v = v
        self.asked = 0

    def __eq__(self, other):
        self.asked += 1
        return isinstance(other, Val) and self.v == other.v

    __hash__ = None


def loop(it):
    out = []
    for x in it:
        out.append(x)
    return out


class IterationTests(unittest.TestCase):
    def test_for_loops(self):
        base = {("k", i): i for i in range(8)}
        dd = defaultdict(int, base)
        ct = Counter("abracadabra")
        pl = Plain(base)
        for _ in range(N):
            self.assertEqual(loop(dd), list(base))
            self.assertEqual(loop(pl), list(base))
            self.assertEqual(loop(ct), ["a", "b", "r", "c", "d"])
            self.assertEqual([k for k in dd if k[1] % 2], [("k", 1), ("k", 3), ("k", 5), ("k", 7)])
            self.assertEqual(sum(1 for _ in ct), 5)
        self.assertEqual(loop(defaultdict(list)), [])

    def test_collectors(self):
        ct = Counter("mississippi")
        dd = defaultdict(list, {3: "c", 1: "a", 2: "b"})
        for _ in range(N):
            self.assertEqual(list(ct), ["m", "i", "s", "p"])
            self.assertEqual(sorted(dd), [1, 2, 3])
            self.assertEqual(tuple(dd), (3, 1, 2))
            self.assertEqual(set(Plain(a=1, b=2)), {"a", "b"})
            self.assertEqual(max(ct, key=ct.get), "i")
            self.assertEqual(min(dd, key=dd.get), 1)
            self.assertEqual(sorted(ct, key=ct.get), ["m", "p", "i", "s"])
            self.assertEqual(",".join(ct), "m,i,s,p")
            a, b, c = dd
            self.assertEqual((a, b, c), (3, 1, 2))

    def test_override_of_iter_is_used(self):
        d = Doubled(a=1, b=2)
        for _ in range(N):
            self.assertEqual(loop(d), ["a", "a", "b", "b"])
            self.assertEqual(list(d), ["a", "a", "b", "b"])
            self.assertEqual(sorted(d), ["a", "a", "b", "b"])

    def test_size_change_under_a_loop_raises(self):
        for _ in range(50):
            dd = defaultdict(int, {i: i for i in range(5)})
            with self.assertRaises(RuntimeError):
                for k in dd:
                    dd[k + 100] = 1
            ct = Counter("abc")
            with self.assertRaises(RuntimeError):
                for k in ct:
                    del ct[k]

    def test_value_change_under_a_loop_is_fine(self):
        dd = defaultdict(int, {i: i for i in range(5)})
        for k in dd:
            dd[k] += 10
        self.assertEqual(list(dd.values()), [10, 11, 12, 13, 14])

    def test_missing_key_read_under_a_loop_raises(self):
        dd = defaultdict(int, {1: 1, 2: 2})
        with self.assertRaises(RuntimeError):
            for k in dd:
                dd[k * 10]


class EqualityTests(unittest.TestCase):
    def test_plain_values(self):
        base = {("k", i): i * 1.5 for i in range(10)}
        sbase = {"s%d" % i: "v%d" % i for i in range(10)}
        for _ in range(N):
            self.assertEqual(defaultdict(int, base), base)
            self.assertEqual(base, Plain(base))
            self.assertEqual(Counter("aab"), {"a": 2, "b": 1})
            self.assertEqual(defaultdict(str, sbase), OrderedDict(sbase))
            self.assertNotEqual(defaultdict(int, base), {**base, ("k", 3): 0.0})
            self.assertNotEqual(Plain(sbase), {**sbase, "extra": 1})
            self.assertNotEqual(Plain(sbase), {k + "x": v for k, v in sbase.items()})
            self.assertTrue({1: None, 2: True, 3: b"x"} == {3: b"x", 2: True, 1: None})
            self.assertFalse({1: None} == {1: False})
            self.assertFalse({1: b"x"} == {1: b"y"})

    def test_mixed_numbers_and_nans(self):
        nan = float("nan")
        for _ in range(N):
            self.assertEqual({1: 1, 2: 2.0}, {1: 1.0, 2: 2})
            self.assertEqual({True: "a"}, {1: "a"})
            self.assertEqual({"x": nan}, {"x": nan})
            self.assertNotEqual({"x": float("nan")}, {"x": float("nan")})
            self.assertEqual({(1, "a"): (1, 2)}, {(1, "a"): (1, 2)})
            self.assertNotEqual({"a": [1]}, {"a": [2]})
            self.assertEqual({"a": {"b": [1, {"c": 2}]}}, {"a": {"b": [1, {"c": 2}]}})

    def test_values_with_eq(self):
        for _ in range(50):
            a, b = Val(1), Val(1)
            self.assertEqual({"k": a, "n": 1}, {"n": 1, "k": b})
            self.assertGreater(a.asked + b.asked, 0)
            self.assertNotEqual({"k": Val(1)}, {"k": Val(2)})
            same = Val(3)
            self.assertEqual({"k": same}, {"k": same})
            self.assertEqual(same.asked, 0)

    def test_ordered_dict_order_and_overrides(self):
        for _ in range(N):
            a = OrderedDict([(1, "a"), (2, "b")])
            b = OrderedDict([(2, "b"), (1, "a")])
            self.assertNotEqual(a, b)
            self.assertEqual(a, dict(b))
            self.assertEqual(dict(a), b)
            self.assertEqual(a, OrderedDict(a))
            self.assertFalse(NeverEqual(a=1) == NeverEqual(a=1))
            self.assertFalse(NeverEqual(a=1) == {"a": 1})
            self.assertFalse({"a": 1} == NeverEqual(a=1))


class CopyTests(unittest.TestCase):
    def test_defaultdict(self):
        for _ in range(N):
            dd = defaultdict(list, {("k", 1): [1], "s": [2]})
            c = dd.copy()
            self.assertIs(type(c), defaultdict)
            self.assertIs(c.default_factory, list)
            self.assertEqual(c, dd)
            self.assertIs(c[("k", 1)], dd[("k", 1)])
            c["new"].append(1)
            self.assertNotIn("new", dd)
            d2 = defaultdict(int, dd)
            self.assertEqual(dict(d2), dict(dd))
            self.assertIs(d2.default_factory, int)
            d3 = defaultdict(None, Counter("aab"))
            self.assertEqual(dict(d3), {"a": 2, "b": 1})
            with self.assertRaises(KeyError):
                d3["zz"]
            self.assertEqual(defaultdict(int, {}).copy(), {})

    def test_counter(self):
        for _ in range(N):
            ct = Counter("abracadabra")
            c = ct.copy()
            self.assertIs(type(c), Counter)
            self.assertEqual(c.most_common(2), [("a", 5), ("b", 2)])
            c["a"] += 1
            self.assertEqual(ct["a"], 5)
            c2 = Counter(ct)
            c2.update(ct)
            self.assertEqual(c2["a"], 10)
            d = {}
            d.update(ct)
            self.assertEqual(list(d), ["a", "b", "r", "c", "d"])
            self.assertEqual({**ct}, dict(ct))
            merged = {"z": 0}
            merged.update(defaultdict(int, a=1))
            self.assertEqual(merged, {"z": 0, "a": 1})

    def test_ordered_dict(self):
        for _ in range(N):
            od = OrderedDict([(("k", i), i) for i in range(6)])
            od.move_to_end(("k", 1))
            od.move_to_end(("k", 4), last=False)
            want = [("k", 4), ("k", 0), ("k", 2), ("k", 3), ("k", 5), ("k", 1)]
            c = od.copy()
            self.assertIs(type(c), OrderedDict)
            self.assertEqual(list(c), want)
            self.assertEqual(list(dict(od)), want)
            self.assertEqual(list(OrderedDict(od).items()), [(k, k[1]) for k in want])
            c[("k", 9)] = 9
            c.move_to_end(("k", 0))
            self.assertEqual(list(od), want)
            d = {}
            d.update(od)
            self.assertEqual(list(d), want)
            self.assertEqual(OrderedDict().copy(), OrderedDict())
            self.assertEqual(dict(OrderedDict()), {})

    def test_ordered_dict_stores_with_tuple_and_temporary_keys(self):
        for _ in range(N):
            od = OrderedDict()
            for j in range(8):
                od[(j % 4, "k")] = j
                od["s" + str(j % 3)] = j
            self.assertEqual(
                list(od.items()),
                [((0, "k"), 4), ("s0", 6), ((1, "k"), 5), ("s1", 7), ((2, "k"), 6), ("s2", 5), ((3, "k"), 7)],
            )
            od[(0, "k")] += 10
            self.assertEqual(od[(0, "k")], 14)
            self.assertEqual(od.popitem(), ((3, "k"), 7))
            self.assertEqual(od.popitem(last=False), ((0, "k"), 14))
            with self.assertRaises(TypeError):
                od[[1, 2]] = 3
            with self.assertRaises(TypeError):
                od[([1], 2)] = 3
            self.assertEqual(len(od), 5)

    def test_ordered_dict_copy_after_deletes_and_moves(self):
        for _ in range(N):
            od = OrderedDict((i, str(i)) for i in range(8))
            del od[3]
            od[3] = "again"
            c = od.copy()
            self.assertEqual(list(c), [0, 1, 2, 4, 5, 6, 7, 3])
            self.assertEqual(c, od)
            c2 = OrderedDict(od)
            self.assertEqual(list(c2.items()), list(od.items()))
            od.move_to_end(0)
            c3 = od.copy()
            self.assertEqual(list(c3), [1, 2, 4, 5, 6, 7, 3, 0])
            c3[99] = "new"
            c3.move_to_end(1)
            self.assertEqual(list(od), [1, 2, 4, 5, 6, 7, 3, 0])
            self.assertEqual(list(reversed(c3))[:2], [1, 99])
            self.assertEqual(c3.popitem(), (1, "1"))
            self.assertNotIn(99, od)

    def test_ordered_dict_subclass_copy(self):
        class Sub(OrderedDict):
            pass

        s = Sub(a=1, b=2)
        s.move_to_end("a")
        c = s.copy()
        self.assertIs(type(c), Sub)
        self.assertEqual(list(c.items()), [("b", 2), ("a", 1)])
        self.assertEqual(list(dict(s)), ["b", "a"])

    def test_keys_with_python_hash(self):
        class K:
            def __init__(self, v):
                self.v = v

            def __hash__(self):
                return hash(self.v)

            def __eq__(self, other):
                return isinstance(other, K) and self.v == other.v

        for _ in range(50):
            od = OrderedDict([(K(1), "a"), (K(2), "b")])
            c = od.copy()
            self.assertEqual([k.v for k in c], [1, 2])
            self.assertEqual(c[K(2)], "b")
            self.assertEqual([k.v for k in dict(od)], [1, 2])
            dd = defaultdict(int, {K(1): 1})
            self.assertEqual(dd.copy()[K(1)], 1)
            self.assertEqual({K(1): 1}, defaultdict(int, {K(1): 1}))


if __name__ == "__main__":
    unittest.main()
