"""Compiled `for t in enumerate(xs)`, `for kv in d.items()` and `for t in
zip(xs, ys)` (the pair stored whole) refill the local's previous pair in
place when nothing else holds it; the pairs seen, pairs kept past the step
(appended, aliased, used as keys, hashed), items whose release
finalizes, a local rebound inside the body, exhaustion, a dict changed
mid-loop, and identity against a list of pairs match the general loop."""

import gc
import unittest


class Q:
    def __init__(self, v):
        self.v = v


class Fin:
    dels = []

    def __init__(self, v):
        self.v = v

    def __del__(self):
        Fin.dels.append(self.v)


class ForPairStore(unittest.TestCase):
    def test_pairs(self):
        qs = [Q(i) for i in range(40)]
        d = {i: q for i, q in enumerate(qs)}
        for _ in range(200):
            n = 0
            for t in enumerate(qs):
                self.assertIs(t[1], qs[t[0]])
                n += 1
            for kv in d.items():
                self.assertIs(kv[1], qs[kv[0]])
                n += 1
            for t in zip(qs, range(40)):
                self.assertIs(t[0], qs[t[1]])
                n += 1
            self.assertEqual(n, 120)
            self.assertEqual(t, (qs[39], 39))

    def test_kept(self):
        xs = list("abcdefgh")
        for _ in range(300):
            kept = []
            for t in enumerate(xs):
                kept.append(t)
            self.assertEqual(kept, list(enumerate(xs)))
            self.assertEqual(len({id(t) for t in kept}), len(xs))
            hs = []
            alias = None
            for t in enumerate(xs):
                hs.append(hash(t))
                if t[0] == 3:
                    alias = t
            self.assertEqual(alias, (3, "d"))
            self.assertEqual(hs, [hash(p) for p in enumerate(xs)])
            seen = {}
            for t in enumerate(xs):
                seen[t] = 1
            self.assertEqual(list(seen), list(enumerate(xs)))

    def test_finalizing_items(self):
        for _ in range(100):
            Fin.dels.clear()
            out = []
            for t in enumerate(Fin(i) for i in range(5)):
                out.append(t[0])
            del t
            gc.collect()
            self.assertEqual(out, [0, 1, 2, 3, 4])
            self.assertEqual(sorted(Fin.dels), [0, 1, 2, 3, 4])
            # A value replaced in the body: the old pair's item only the
            # pair holds, released (and finalized) as the next pair lands.
            Fin.dels.clear()
            d = {i: Fin(i) for i in range(6)}
            for kv in d.items():
                self.assertIsInstance(kv[1], Fin)
                d[kv[0]] = 0
            del kv
            gc.collect()
            self.assertEqual(sorted(Fin.dels), [0, 1, 2, 3, 4, 5])
            self.assertEqual(list(d.values()), [0] * 6)

    def test_rebound_and_mutation(self):
        xs = [Q(i) for i in range(10)]
        for _ in range(300):
            out = []
            for t in enumerate(xs):
                out.append(t[0])
                t = (t[0], "x")
            self.assertEqual(out, list(range(10)))
            d = {i: i for i in range(10)}
            with self.assertRaises(RuntimeError):
                for kv in d.items():
                    d[kv[0] + 100] = 0
            for t in enumerate(()):
                self.fail()

    def test_identity_of_listed_pairs(self):
        pairs = [(i, str(i)) for i in range(10)]
        for _ in range(300):
            for t in pairs:
                self.assertIs(t, pairs[t[0]])
            for t in iter(pairs):
                self.assertIs(t, pairs[t[0]])


if __name__ == "__main__":
    unittest.main()
