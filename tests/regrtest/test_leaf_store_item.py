"""Effect leaves that store into a dict or list (`self._d[k] = v` in a
`__setitem__`, a memo's `self.cache[k] = v`): the stores land with every
kind of key and value; a list's negative index; an index out of range
(IndexError) and an unhashable key (TypeError) raise as the general call
does; a key with a Python `__hash__`, a store followed by an attribute
store, a store before something that can still fail, and a displaced
value with a finalizer all store exactly once; and calls from compiled
loops, `map()` and `sum()`-style native callers agree."""

import unittest


class D:
    def __init__(self):
        self._d = {}

    def __setitem__(self, k, v):
        self._d[k] = v


class L:
    def __init__(self, n):
        self.xs = [0] * n

    def __setitem__(self, i, v):
        self.xs[i] = v


class Memo:
    def __init__(self):
        self.cache = {}
        self.misses = 0

    def put(self, k, v):
        self.cache[k] = v
        return v

    def put_count(self, k, v):
        self.cache[k] = v
        self.misses = self.misses + 1

    def put_then_index(self, k, v, seq):
        self.cache[k] = v
        return seq[k]


class Chain:
    """`xml.dom.pulldom`'s event list: `emit` reads an item out of the
    node it then unlinks, the store displacing that node's last reference."""

    def __init__(self):
        self.first = [None, None]
        self.last = self.first

    def push(self, x):
        self.last[1] = [x, None]
        self.last = self.last[1]

    def emit(self):
        rc = self.first[1][0]
        self.first[1] = self.first[1][1]
        return rc


class K:
    def __init__(self, n):
        self.n = n

    def __hash__(self):
        return self.n

    def __eq__(self, o):
        return isinstance(o, K) and o.n == self.n


class Fin:
    dels = 0

    def __del__(self):
        Fin.dels += 1


class LeafStoreItem(unittest.TestCase):
    def test_dict_and_list(self):
        d, l = D(), L(4)
        for i in range(3000):
            d[i % 7] = i
            d["s%d" % (i % 3)] = [i]
            d[(i % 2, "t")] = None
            l[i % 4] = i
            l[-1] = "last"
        self.assertEqual(d._d[6], 2999 - (2999 - 6) % 7)
        self.assertEqual(d._d["s2"], [2999])
        self.assertEqual(l.xs, [2996, 2997, 2998, "last"])
        self.assertEqual(list(map(Memo().put, range(5), "abcde")), list("abcde"))

    def test_read_from_displaced(self):
        c, got = Chain(), []
        for i in range(3000):
            c.push(("ev", [i], "x%d" % i))
        for i in range(3000):
            got.append(c.emit())
        self.assertEqual(got[4], ("ev", [4], "x4"))
        self.assertEqual(got[-1], ("ev", [2999], "x2999"))

    def test_errors_and_declines(self):
        l, d, m = L(2), D(), Memo()
        for i in range(500):
            with self.assertRaises(IndexError):
                l[5] = 1
            with self.assertRaises(TypeError):
                d[[1]] = 1
            d[K(i % 3)] = i
            m.put_count(i % 5, i)
            with self.assertRaises(IndexError):
                m.put_then_index(i, i, [])
        self.assertEqual(len(d._d), 3)
        self.assertEqual(m.misses, 500)
        self.assertEqual(m.cache[499], 499)
        f = D()
        for i in range(300):
            f[0] = Fin()
        f[0] = 0
        self.assertEqual(Fin.dels, 300)


if __name__ == "__main__":
    unittest.main()
