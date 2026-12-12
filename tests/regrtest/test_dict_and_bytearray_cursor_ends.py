"""Loops that step and end over cursors in compiled code:
`enumerate(d.items())`, `enumerate(bytearray)`, a comprehension over a
bytearray, a `ChainMap` (whose iterator walks a dict only it holds),
`enumerate(set)`, `reversed(dict)`, `enumerate(StringIO)`, and the ends of
`reversed()`, `chain()`, `map()` and a deque inside generator expressions
that `sum()` and `any()` step. A shared cursor stays exhausted after its
end, and a size change still raises, as in CPython."""

import collections
import gc
import io
import itertools
import unittest

N = 3000


class Ends(unittest.TestCase):
    def test_enumerate_dict_views(self):
        d = {"a": 1, "b": 2, "c": 3}
        for view, want in (
            (d.items, [(0, ("a", 1)), (1, ("b", 2)), (2, ("c", 3))]),
            (d.keys, [(0, "a"), (1, "b"), (2, "c")]),
            (d.values, [(0, 1), (1, 2), (2, 3)]),
        ):
            out = None
            for _ in range(N):
                out = []
                for i, x in enumerate(view()):
                    out.append((i, x))
            self.assertEqual(out, want)

    def test_shared_dict_cursor_stays_exhausted(self):
        for _ in range(N):
            d = {1: "x", 2: "y"}
            it = iter(d.items())
            n = 0
            for i, kv in enumerate(it):
                n += 1
            d[3] = "z"
            self.assertEqual(n, 2)
            self.assertEqual(list(it), [])

    def test_changed_dict_still_raises(self):
        for _ in range(N // 10):
            d = {1: 1, 2: 2}
            with self.assertRaises(RuntimeError):
                for i, k in enumerate(d):
                    if i == 1:
                        d[i + 10] = 0

    def test_bytearray(self):
        ba = bytearray(b"abc")
        out = comp = None
        for _ in range(N):
            out = [(i, b) for i, b in enumerate(ba)]
            comp = [b for b in ba]
        self.assertEqual(out, [(0, 97), (1, 98), (2, 99)])
        self.assertEqual(comp, [97, 98, 99])

    def test_shared_bytearray_cursor_stays_exhausted(self):
        for _ in range(N):
            ba = bytearray(b"ab")
            it = iter(ba)
            self.assertEqual([b for b in it], [97, 98])
            ba.append(99)
            self.assertEqual(list(it), [])
            it = iter(ba)
            for i, b in enumerate(it):
                pass
            ba.append(100)
            self.assertEqual(list(it), [])

    def test_chainmap(self):
        cm = collections.ChainMap({"a": 1, "b": 2}, {"b": 3, "c": 4})
        out = comp = None
        for _ in range(N):
            out = []
            for k in cm:
                out.append(k)
            comp = [k for k in cm]
        self.assertEqual(sorted(out), ["a", "b", "c"])
        self.assertEqual(comp, out)

    def test_temporary_dict_with_finalizing_keys(self):
        died = []

        class K:
            def __init__(self, n):
                self.n = n

            def __del__(self):
                died.append(self.n)

            def __hash__(self):
                return self.n

            def __eq__(self, other):
                return isinstance(other, K) and other.n == self.n

        for _ in range(N // 10):
            died.clear()
            seen = []
            for k in iter({K(1): 0, K(2): 0}):
                seen.append(k.n)
            del k
            gc.collect()
            self.assertEqual(seen, [1, 2])
            self.assertEqual(sorted(died), [1, 2])


    def test_enumerate_set(self):
        s = {1, 2, 3}
        out = None
        for _ in range(N):
            out = sorted(x for i, x in enumerate(s))
            n = 0
            for t in enumerate(s):
                n += 1
        self.assertEqual(out, [1, 2, 3])
        self.assertEqual(n, 3)
        for _ in range(N // 10):
            s = {1, 2}
            with self.assertRaises(RuntimeError):
                for i, x in enumerate(s):
                    s.add(i + 10)

    def test_reversed_dict(self):
        d = {"a": 1, "b": 2, "c": 3}
        out = comp = items = None
        for _ in range(N):
            out = [(i, k) for i, k in enumerate(reversed(d))]
            comp = [k for k in reversed(d)]
            items = [kv for kv in reversed(d.items())]
        self.assertEqual(out, [(0, "c"), (1, "b"), (2, "a")])
        self.assertEqual(comp, ["c", "b", "a"])
        self.assertEqual(items, [("c", 3), ("b", 2), ("a", 1)])
        for _ in range(N // 10):
            d = {1: 1, 2: 2}
            with self.assertRaises(RuntimeError):
                for k in reversed(d):
                    d[k + 10] = 0

    def test_generator_expression_ends(self):
        xs = [1, 2, 3]
        dq = collections.deque(xs)
        r = None
        for _ in range(N):
            r = (
                sum(1 for x in reversed(xs)),
                sum(1 for x in itertools.chain(xs, (4, 5))),
                any(x is None for x in map(abs, xs)),
                any(x is None for x in dq),
                sum(x for x in filter(None, [0, 1, 2])),
            )
        self.assertEqual(r, (3, 5, False, False, 3))
        it = reversed(xs)
        g = (x for x in it)
        self.assertEqual(sum(1 for _ in g), 3)
        xs.append(4)
        self.assertEqual(list(it), [])

    def test_enumerate_stringio(self):
        out = None
        for _ in range(N):
            s = io.StringIO("a\nb\nc")
            out = [(i, line) for i, line in enumerate(s)]
            pairs = []
            for t in enumerate(io.StringIO("x\ny\n")):
                pairs.append(t)
        self.assertEqual(out, [(0, "a\n"), (1, "b\n"), (2, "c")])
        self.assertEqual(pairs, [(0, "x\n"), (1, "y\n")])
        s = io.StringIO("p\nq\n")
        for _ in range(N // 10):
            s.seek(0)
            got = [line for i, line in enumerate(s)]
            self.assertEqual(got, ["p\n", "q\n"])
            self.assertEqual(s.tell(), 4)


if __name__ == "__main__":
    unittest.main()
