"""Dict and set lookups by tuple keys, dict displays keyed by tuples,
hash() of tuples, and list.extend() and list() of dicts, sets and views.

Loops run each operation enough times for compiled code to take it.
"""

import unittest

LOOPS = 3000


class Eq:
    """Hashes by value and counts the __eq__ calls made on it."""

    calls = 0

    def __init__(self, v):
        self.v = v

    def __hash__(self):
        return hash(self.v)

    def __eq__(self, other):
        Eq.calls += 1
        return isinstance(other, Eq) and self.v == other.v


class TupleKeyLookups(unittest.TestCase):
    def test_equal_but_distinct_tuple_keys(self):
        keys = [(i, str(i)) for i in range(50)]
        d = {k: i for i, k in enumerate(keys)}
        total = hits = 0
        for n in range(LOOPS):
            i = n % 50
            probe = (i, str(i))
            self.assertIsNot(probe, keys[i])
            total += d[probe]
            hits += probe in d
            self.assertEqual(d.get(probe), i)
        self.assertEqual(hits, LOOPS)
        self.assertEqual(total, sum(n % 50 for n in range(LOOPS)))

    def test_same_tuple_object(self):
        keys = [(i, i + 1) for i in range(40)]
        d = {k: i for i, k in enumerate(keys)}
        s = set(keys)
        for n in range(LOOPS):
            k = keys[n % 40]
            self.assertEqual(d[k], n % 40)
            self.assertIn(k, d)
            self.assertIn(k, s)

    def test_misses(self):
        d = {(1, "a"): 1, (2, "b"): 2}
        for n in range(LOOPS):
            self.assertNotIn((n + 3, "a"), d)
            self.assertNotIn((1, "b"), d)
            self.assertIsNone(d.get((1, "a", 0)))
            with self.assertRaises(KeyError):
                d[(1, "z")]

    def test_mixed_number_items(self):
        d = {(1, "x"): "int", (2.5, "y"): "float"}
        for n in range(LOOPS):
            self.assertEqual(d[(True, "x")], "int")
            self.assertEqual(d[(1.0, "x")], "int")
            self.assertIn((True, "x"), d)
            self.assertEqual(d[(2.5, "y")], "float")
            self.assertNotIn((False, "x"), d)

    def test_items_with_python_eq(self):
        d = {(Eq(1), 2): "a"}
        Eq.calls = 0
        for n in range(200):
            self.assertEqual(d[(Eq(1), 2)], "a")
            self.assertIn((Eq(1), 2), d)
        self.assertEqual(Eq.calls, 400)
        k = next(iter(d))
        Eq.calls = 0
        for n in range(200):
            self.assertEqual(d[k], "a")
        self.assertEqual(Eq.calls, 0)

    def test_tuple_key_store(self):
        d = {}
        for n in range(LOOPS):
            d[(n % 30, "k")] = n
        self.assertEqual(len(d), 30)
        self.assertEqual(d[(29, "k")], LOOPS - 1)
        k = (1, "k")
        d[k] = "new"
        self.assertEqual(d[(1, "k")], "new")


class TupleKeyedDisplays(unittest.TestCase):
    def test_display_keyed_by_long_tuple(self):
        t = tuple(range(1000))
        u = tuple(range(1000))
        for n in range(LOOPS // 10):
            d = {t: n}
            self.assertEqual(d[u], n)
            both = {t: 1, u: 2}
            self.assertEqual(both, {t: 2})
            self.assertIs(next(iter(both)), t)

    def test_display_mixed_keys(self):
        a = (1, 2)
        for n in range(LOOPS):
            d = {a: 1, "s": 2, 3: 3}
            self.assertEqual(list(d), [(1, 2), "s", 3])
            d2 = {a: 1, (1, 2): 2}
            self.assertEqual(d2, {(1, 2): 2})

    def test_display_with_python_eq_items(self):
        x, y = Eq(1), Eq(1)
        Eq.calls = 0
        for n in range(200):
            d = {(x,): 1, (y,): 2}
            self.assertEqual(len(d), 1)
            self.assertEqual(d[(x,)], 2)
        self.assertGreater(Eq.calls, 0)

    def test_unhashable_tuple_key(self):
        for n in range(200):
            with self.assertRaises(TypeError):
                {(1, []): 1}


class TupleHash(unittest.TestCase):
    def test_hash_repeats(self):
        t = tuple(range(1000))
        first = hash(t)
        for n in range(LOOPS):
            self.assertEqual(hash(t), first)
        self.assertEqual(hash(tuple(range(1000))), first)

    def test_unhashable_raises_each_time(self):
        t = (1, [2])
        for n in range(200):
            with self.assertRaises(TypeError):
                hash(t)

    def test_nested(self):
        t = ((1, "a"), (2, ("b", 3)))
        h = hash(t)
        for n in range(LOOPS):
            self.assertEqual(hash(t), h)
            self.assertEqual(hash(((1, "a"), (2, ("b", 3)))), h)


class ExtendFromMappings(unittest.TestCase):
    def test_extend_from_views(self):
        d = {i: str(i) for i in range(20)}
        for k in range(0, 20, 3):
            del d[k]
        for n in range(LOOPS // 10):
            xs = [-1]
            xs.extend(d.values())
            self.assertEqual(xs, [-1] + list(d.values()))
            ys = []
            ys.extend(d)
            self.assertEqual(ys, [k for k in d])
            zs = []
            zs.extend(d.keys())
            zs.extend(d.items())
            self.assertEqual(zs, list(d) + [(k, v) for k, v in d.items()])

    def test_extend_from_sets(self):
        s = {1, "a", (2, 3)}
        f = frozenset(range(10))
        for n in range(LOOPS // 10):
            xs = []
            xs.extend(s)
            self.assertEqual(sorted(map(repr, xs)), sorted(map(repr, s)))
            ys = [0]
            ys += f
            self.assertEqual(ys, [0] + list(f))

    def test_collect_after_deletes(self):
        d = {str(i): [i] for i in range(100)}
        for k in list(d)[::2]:
            del d[k]
        vals = list(d.values())
        self.assertEqual(vals, [[i] for i in range(1, 100, 2)])
        self.assertEqual(tuple(d), tuple(str(i) for i in range(1, 100, 2)))
        s = set(range(50))
        for i in range(0, 50, 5):
            s.discard(i)
        self.assertEqual(sorted(list(s)), [i for i in range(50) if i % 5])
        vals[0].append("x")
        self.assertEqual(d["1"], [1, "x"])


if __name__ == "__main__":
    unittest.main()
