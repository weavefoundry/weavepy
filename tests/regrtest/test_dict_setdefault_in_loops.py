"""dict.setdefault() called in hot loops: hits, misses, odd keys and
defaults, and receivers that aren't plain dicts."""

import unittest

ROUNDS = 400


class Noisy:
    dead = 0

    def __del__(self):
        Noisy.dead += 1


class Key:
    def __init__(self, k):
        self.k = k

    def __hash__(self):
        return hash(self.k)

    def __eq__(self, other):
        return isinstance(other, Key) and other.k == self.k


class Sub(dict):
    def setdefault(self, k, d=None):
        return ("sub", k, d)


class SetdefaultTests(unittest.TestCase):
    def test_trie(self):
        words = ["ab", "abc", "b", "ba", "abd", "c"] * 50
        root = {}
        for w in words:
            node = root
            for ch in w:
                node = node.setdefault(ch, {})
            node["$"] = node.get("$", 0) + 1
        self.assertEqual(sorted(root), ["a", "b", "c"])
        self.assertEqual(root["a"]["b"]["$"], 50)
        self.assertEqual(root["a"]["b"]["c"]["$"], 50)
        self.assertEqual(root["c"], {"$": 50})

    def test_one_argument(self):
        d = {}
        for i in range(ROUNDS):
            self.assertIsNone(d.setdefault(i % 7))
        self.assertEqual(d, dict.fromkeys(range(7)))
        d[3] = "x"
        for _ in range(ROUNDS):
            self.assertEqual(d.setdefault(3), "x")

    def test_same_object_back(self):
        d = {}
        lists = []
        for i in range(ROUNDS):
            got = d.setdefault(i % 5, [])
            got.append(i)
            lists.append(got)
        self.assertIs(lists[0], lists[5])
        self.assertEqual(d[0], list(range(0, ROUNDS, 5)))

    def test_unhashable_key(self):
        d = {}
        for _ in range(ROUNDS):
            with self.assertRaises(TypeError):
                d.setdefault([1], 2)
        self.assertEqual(d, {})

    def test_instance_keys(self):
        d = {}
        for i in range(ROUNDS):
            d.setdefault(Key(i % 3), []).append(i)
        self.assertEqual(sorted(k.k for k in d), [0, 1, 2])
        self.assertEqual(len(d[Key(1)]), ROUNDS // 3)

    def test_default_finalized(self):
        d = {"k": 1}
        Noisy.dead = 0
        for i in range(ROUNDS):
            self.assertEqual(d.setdefault("k", Noisy()), 1)
        self.assertEqual(Noisy.dead, ROUNDS)
        kept = d.setdefault("n", Noisy())
        self.assertIs(d["n"], kept)
        self.assertEqual(Noisy.dead, ROUNDS)

    def test_subclass_receivers(self):
        s = Sub()
        for i in range(ROUNDS):
            self.assertEqual(s.setdefault(i, {}), ("sub", i, {}))
        self.assertEqual(len(s), 0)
        recvs = [{}, Sub(), {"a": 0}]
        for i in range(ROUNDS):
            r = recvs[i % 3].setdefault("a", i)
            if i % 3 == 1:
                self.assertEqual(r, ("sub", "a", i))
            else:
                self.assertEqual(r, 0)

    def test_wrong_arguments(self):
        d = {}
        for _ in range(ROUNDS):
            with self.assertRaises(TypeError):
                d.setdefault()
            with self.assertRaises(TypeError):
                d.setdefault(1, 2, 3)
        self.assertEqual(d, {})


if __name__ == "__main__":
    unittest.main()
