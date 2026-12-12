"""Keyword calls of `**kwargs` functions append each collected keyword
without probing for a repeat; the dictionaries (keys in call order,
values, length), many keywords, keywords that also bind named
parameters, a dictionary the callee returns or stores, one it changes,
and the duplicate-keyword and unexpected-keyword errors match the
general call."""

import unittest


def count(**k):
    return len(k)


def keys(**k):
    return tuple(k)


def give(**k):
    return k


def mixed(a, b=2, **k):
    return (a, b, sorted(k.items()))


kept = []


def keep(**k):
    kept.append(k)
    return len(kept)


def change(**k):
    k["z"] = 0
    return sorted(k)


class KwargsUniqueAppend(unittest.TestCase):
    def test_leaf_calls(self):
        n = 0
        for i in range(3000):
            n += count(a=i, b=2)
            self.assertEqual(keys(b=1, a=2, c=3), ("b", "a", "c"))
        self.assertEqual(n, 6000)

    def test_many_keywords(self):
        for i in range(500):
            d = give(k0=0, k1=1, k2=2, k3=3, k4=4, k5=5, k6=6, k7=7, k8=8,
                     k9=9, k10=10, k11=11, k12=12, k13=13, k14=i)
            self.assertEqual(list(d), ["k%d" % j for j in range(15)])
            self.assertEqual(d["k14"], i)
            self.assertEqual(d.get("k3"), 3)
            self.assertNotIn("k15", d)

    def test_escaping_dicts(self):
        out = [give(a=i, b=-i) for i in range(1000)]
        self.assertEqual(out[7], {"a": 7, "b": -7})
        self.assertEqual(len({id(d) for d in out}), 1000)
        kept.clear()
        for i in range(500):
            keep(x=i)
        self.assertEqual([d["x"] for d in kept], list(range(500)))
        for i in range(500):
            self.assertEqual(change(y=i, a=1), ["a", "y", "z"])

    def test_named_and_errors(self):
        for i in range(1000):
            self.assertEqual(mixed(1, c=3, b=i, d=4), (1, i, [("c", 3), ("d", 4)]))
            self.assertEqual(mixed(a=5, e=1), (5, 2, [("e", 1)]))
        with self.assertRaises(TypeError):
            mixed(1, a=2)
        with self.assertRaises(TypeError):
            give(**{"a": 1}, a=2)
        with self.assertRaises(SyntaxError):
            compile("give(a=1, a=2)", "<kw>", "eval")


if __name__ == "__main__":
    unittest.main()
