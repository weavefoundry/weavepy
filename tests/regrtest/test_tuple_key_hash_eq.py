"""Dictionary lookups by tuples of strings and ints.

Compiled subscripts hash a tuple of plain items in one pass and compare
the same string by its identity first; equal strings that are different
objects, mixed kinds and colliding hashes must still compare as CPython
does.
"""

import unittest

N = 3000


def walk(trans, events, n=N):
    st = "idle"
    for _ in range(n):
        for e in events:
            st = trans[(st, e)]
    return st


class TupleKeyHashEqTest(unittest.TestCase):
    def test_state_machine(self):
        trans = {("idle", "go"): "run", ("run", "stop"): "idle", ("run", "go"): "run"}
        self.assertEqual(walk(trans, ["go", "go", "stop"]), "idle")

    def test_equal_strings_not_identical(self):
        trans = {("idle", "go"): "run", ("run", "stop"): "idle"}
        go = "".join(["g", "o"])
        stop = "".join(["st", "op"])
        self.assertIsNot(go, "go")
        self.assertEqual(walk(trans, [go, stop]), "idle")

    def test_mixed_items(self):
        d = {(1, "a"): 1, ("a", 1): 2, (1, 1): 3, (True, "a"): 4}
        out = None
        for _ in range(N):
            out = (d[(1, "a")], d[("a", 1)], d[(1, 1)])
        self.assertEqual(out, (4, 2, 3))
        self.assertEqual(d[(1.0, "a")], 4)
        with self.assertRaises(KeyError):
            d[("a", 2)]

    def test_hash_matches(self):
        for key in [("a", 1), (), ("",), (1, 2, 3), ("x" * 100, -1)]:
            t = tuple(list(key))
            self.assertEqual(hash(t), hash(key))
            d = {t: 1}
            got = 0
            for _ in range(N):
                got = d[key]
            self.assertEqual(got, 1)

    def test_prefix_strings(self):
        base = "abcdef"
        d = {(base[:3], 1): "short", (base, 1): "long"}
        out = None
        for _ in range(N):
            out = (d[("abc", 1)], d[("abcdef", 1)])
        self.assertEqual(out, ("short", "long"))


if __name__ == "__main__":
    unittest.main()
