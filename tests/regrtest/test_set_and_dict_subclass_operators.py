"""Set and dict subclasses under |, &, - and ^, in loops long enough to warm.

A subclass that keeps its base's operator combines as its payload does
and answers a plain set, frozenset or dict; one that overrides the
operator (or the reflected one) runs its own code. A key whose __eq__
raises makes the operation raise, once.
"""

import collections
import unittest

N = 600


class S(set):
    pass


class FS(frozenset):
    pass


class D(dict):
    pass


class Key:
    """Equal by value, with a hash that collides on purpose."""

    calls = 0

    def __init__(self, v):
        self.v = v

    def __hash__(self):
        return 7

    def __eq__(self, other):
        Key.calls += 1
        if isinstance(other, Key) and (self.v == "boom" or other.v == "boom"):
            raise ValueError("boom")
        return isinstance(other, Key) and self.v == other.v


class SetSubclassOperators(unittest.TestCase):
    def test_kept_operators(self):
        s = S({1, 2, 3})
        for _ in range(N):
            r = s | {3, 4}
            self.assertEqual(type(r), set)
            self.assertEqual(r, {1, 2, 3, 4})
            self.assertEqual(type(s & {2, 3, 9}), set)
            self.assertEqual(s & {2, 3, 9}, {2, 3})
            self.assertEqual(s - {1}, {2, 3})
            self.assertEqual(s ^ {3, 4}, {1, 2, 4})
            self.assertEqual(type({0} | s), set)
            self.assertEqual({0} | s, {0, 1, 2, 3})
            self.assertEqual(s | S({7}), {1, 2, 3, 7})
        r.add(99)
        self.assertNotIn(99, s)

    def test_frozenset_kinds(self):
        f = FS({1, 2})
        for _ in range(N):
            self.assertEqual(type(f | {3}), frozenset)
            self.assertEqual(f | {3}, frozenset({1, 2, 3}))
            self.assertEqual(type({3} | f), set)
            self.assertEqual(type(f - S({1})), frozenset)
            self.assertEqual(f ^ frozenset({2, 5}), frozenset({1, 5}))

    def test_overrides(self):
        class Own(set):
            def __or__(self, other):
                return "own"

        class Refl(set):
            def __ror__(self, other):
                return "refl"

        a, b = Own({1}), Refl({2})
        for _ in range(N):
            self.assertEqual(a | {2}, "own")
            self.assertEqual({1} | b, "refl")
            self.assertEqual(type(b | {1}), set)
            self.assertEqual(type(a & {1}), set)

    def test_patched_mid_loop(self):
        class P(set):
            pass

        p = P({1})
        out = []
        for i in range(N):
            if i == N // 2:
                P.__or__ = lambda self, other: "patched"
            out.append(p | {2})
        self.assertEqual(out[0], {1, 2})
        self.assertEqual(out[N // 2 - 1], {1, 2})
        self.assertEqual(out[N // 2], "patched")
        self.assertEqual(out[-1], "patched")

    def test_python_eq_runs_once(self):
        s = S({Key(1), Key(2)})
        for _ in range(N):
            Key.calls = 0
            r = s | {Key(2)}
            self.assertEqual(len(r), 2)
            calls = Key.calls
            self.assertGreater(calls, 0)
        bad = S({Key("boom")})
        for _ in range(N):
            Key.calls = 0
            with self.assertRaises(ValueError):
                bad | {Key(1)}
            self.assertEqual(Key.calls, 1)

    def test_inplace_keeps_instance(self):
        for _ in range(N):
            s = S({1})
            t = s
            s |= {2}
            self.assertIs(s, t)
            self.assertEqual(type(s), S)
            s -= {1}
            self.assertEqual(s, {2})

    def test_mismatch_raises(self):
        s = S({1})
        for _ in range(N):
            with self.assertRaises(TypeError):
                s | [1]
            with self.assertRaises(TypeError):
                s + {1}


class DictSubclassOperators(unittest.TestCase):
    def test_kept_or(self):
        d = D(a=1, b=2)
        for _ in range(N):
            r = d | {"b": 3, "c": 4}
            self.assertEqual(type(r), dict)
            self.assertEqual(r, {"a": 1, "b": 3, "c": 4})
            self.assertEqual(list(r), ["a", "b", "c"])
            self.assertEqual(type({"z": 0} | d), dict)
            self.assertEqual({"z": 0} | d, {"z": 0, "a": 1, "b": 2})
            self.assertEqual(d | D(a=9), {"a": 9, "b": 2})
        r["x"] = 1
        self.assertNotIn("x", d)

    def test_library_subclasses(self):
        dd = collections.defaultdict(int, a=1)
        c = collections.Counter(a=1, b=2)
        for _ in range(N):
            r = dd | {"b": 2}
            self.assertEqual(type(r), collections.defaultdict)
            self.assertIs(r.default_factory, int)
            self.assertEqual(r, {"a": 1, "b": 2})
            self.assertEqual(type(c | collections.Counter(a=5)), collections.Counter)
            self.assertEqual(c | collections.Counter(a=5), collections.Counter(a=5, b=2))
            self.assertEqual(c - collections.Counter(a=1), collections.Counter(b=2))

    def test_unsupported_ops(self):
        d = D(a=1)
        for _ in range(N):
            with self.assertRaises(TypeError):
                d & {"a": 1}
            with self.assertRaises(TypeError):
                d - {"a": 1}
            with self.assertRaises(TypeError):
                d | [("a", 1)]


if __name__ == "__main__":
    unittest.main()
