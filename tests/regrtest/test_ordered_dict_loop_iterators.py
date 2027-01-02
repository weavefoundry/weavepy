"""`for` loops over an `OrderedDict` and over its `keys()`, `values()`
and `items()` views build the order iterator with no Python code: the
same items, the same errors on mutation, and overrides stay in charge."""

import gc
import unittest
import weakref
from collections import OrderedDict

N = 300


class Sub(OrderedDict):
    pass


class LoudIter(OrderedDict):
    def __iter__(self):
        return iter(["loud"])


class LoudItems(OrderedDict):
    def items(self):
        return [("loud", 0)]


def pairs(n):
    return [("k%d" % i, i) for i in range(n)]


class Loops(unittest.TestCase):
    def test_keys_in_order(self):
        od = OrderedDict(pairs(5))
        od.move_to_end("k1")
        od["k9"] = 9
        del od["k3"]
        for _ in range(N):
            got = []
            for k in od:
                got.append(k)
        self.assertEqual(got, ["k0", "k2", "k4", "k1", "k9"])
        self.assertEqual(got, list(od))
        self.assertEqual(got, list(od.keys()))

    def test_views(self):
        od = OrderedDict(pairs(4))
        od.move_to_end("k0")
        for _ in range(N):
            ks, vs, kvs = [], [], []
            for k in od.keys():
                ks.append(k)
            for v in od.values():
                vs.append(v)
            for k, v in od.items():
                kvs.append((k, v))
        self.assertEqual(ks, ["k1", "k2", "k3", "k0"])
        self.assertEqual(vs, [1, 2, 3, 0])
        self.assertEqual(kvs, list(zip(ks, vs)))
        self.assertEqual(kvs, list(od.items()))

    def test_held_view(self):
        od = OrderedDict(pairs(3))
        items, keys = od.items(), od.keys()
        for i in range(N):
            total = 0
            for k, v in items:
                total += v
            for k in keys:
                total += len(k)
        self.assertEqual(total, 3 + 6)
        od["zz"] = 10
        self.assertEqual([k for k in keys], ["k0", "k1", "k2", "zz"])
        self.assertEqual(sum(v for _, v in items), 13)

    def test_empty_and_fresh(self):
        for _ in range(N):
            for k in OrderedDict():
                self.fail("no keys")
            for k, v in OrderedDict().items():
                self.fail("no items")
        bare = OrderedDict.__new__(OrderedDict)
        for k in bare:
            self.fail("no keys")
        bare["a"] = 1
        self.assertEqual([k for k in bare], ["a"])

    def test_subclasses(self):
        s = Sub(pairs(3))
        for _ in range(N):
            a = [k for k in s]
            b = [kv for kv in s.items()]
            c = [k for k in LoudIter(pairs(3))]
            d = [kv for kv in LoudItems(pairs(3)).items()]
        self.assertEqual(a, ["k0", "k1", "k2"])
        self.assertEqual(b, pairs(3))
        self.assertEqual(c, ["loud"])
        self.assertEqual(d, [("loud", 0)])

    def test_break_nested_and_else(self):
        od = OrderedDict(pairs(6))
        for _ in range(N):
            seen = 0
            for k in od:
                if k == "k4":
                    break
                for k2, v2 in od.items():
                    seen += v2 > od[k]
            else:
                self.fail("the loop broke")
        self.assertEqual(seen, 5 + 4 + 3 + 2)

    def test_mutation_during_the_loop(self):
        for _ in range(20):
            od = OrderedDict(pairs(4))
            with self.assertRaises(RuntimeError):
                for k in od:
                    od["new"] = 1
            od = OrderedDict(pairs(4))
            with self.assertRaises(RuntimeError):
                for k, v in od.items():
                    del od[k]
            od = OrderedDict(pairs(4))
            seen = []
            for k in od:
                od[k] = "changed"
                seen.append(k)
            self.assertEqual(seen, ["k0", "k1", "k2", "k3"])
            self.assertEqual(list(od.values()), ["changed"] * 4)

    def test_values_follow_updates(self):
        od = OrderedDict(pairs(3))
        for i in range(N):
            od["k1"] = i
            got = [v for v in od.values()]
        self.assertEqual(got, [0, N - 1, 2])

    def test_loop_in_a_generator(self):
        def walk(od):
            for k, v in od.items():
                yield k, v

        od = OrderedDict(pairs(3))
        for _ in range(N):
            g = walk(od)
            first = next(g)
            rest = list(g)
        self.assertEqual([first] + rest, pairs(3))

    def test_dict_dies_after_its_loop(self):
        class Value:
            pass

        refs = []
        for _ in range(30):
            od = OrderedDict()
            v = Value()
            od["v"] = v
            refs.append(weakref.ref(v))
            for k in od:
                pass
            for k, x in od.items():
                pass
            del od, v, x
        gc.collect()
        self.assertEqual(sum(r() is not None for r in refs), 0)

    def test_iterator_objects_still_work(self):
        od = OrderedDict(pairs(3))
        for _ in range(N):
            it = iter(od)
            first = next(it)
            rest = [k for k in it]
        self.assertEqual((first, rest), ("k0", ["k1", "k2"]))
        self.assertEqual(list(reversed(od)), ["k2", "k1", "k0"])
        self.assertEqual([k for k in reversed(od.keys())], ["k2", "k1", "k0"])

    def test_class_change_is_seen(self):
        class Late(OrderedDict):
            pass

        od = Late(pairs(2))
        for _ in range(N):
            self.assertEqual([k for k in od], ["k0", "k1"])
        Late.__iter__ = lambda self: iter(("late",))
        for _ in range(N):
            self.assertEqual([k for k in od], ["late"])


if __name__ == "__main__":
    unittest.main()
