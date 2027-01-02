"""`sorted`/`list.sort` with a key lambda that reads one part of each item
(`lambda kv: kv[1]`, `lambda r: r["age"]`, `lambda p: p.x`): the order,
stability and `reverse` match the general call, items the shortcut doesn't
serve (strings, other mappings, misses) take the full call and raise
what it raises, and a trace hook still sees every call."""

import sys
import unittest
from collections import OrderedDict

N = 300


class P:
    __slots__ = ("x", "y")

    def __init__(self, x, y):
        self.x = x
        self.y = y


class Q:
    def __init__(self, x):
        self.x = x


class SortLambdaKeyTests(unittest.TestCase):
    def test_index(self):
        d = {"k%d" % i: (i * 7) % 11 for i in range(30)}
        want = sorted(d.items(), key=lambda kv: (kv[1],))
        for _ in range(N):
            self.assertEqual(sorted(d.items(), key=lambda kv: kv[1]), want)
            self.assertEqual(
                sorted(d.items(), key=lambda kv: kv[1], reverse=True),
                sorted(d.items(), key=lambda kv: (kv[1],), reverse=True),
            )
            rows = [[i, -i, i % 3] for i in range(12)]
            self.assertEqual(sorted(rows, key=lambda r: r[-1]), sorted(rows, key=lambda r: (r[2],)))

    def test_str_key(self):
        rows = [{"name": "n%d" % i, "age": (i * 5) % 7} for i in range(20)]
        for _ in range(N):
            out = sorted(rows, key=lambda r: r["age"])
            self.assertEqual([r["age"] for r in out], sorted(r["age"] for r in rows))
            # Stable: equal ages keep their order.
            self.assertEqual(out, sorted(rows, key=lambda r: (r["age"],)))
        with self.assertRaises(KeyError):
            sorted(rows + [{"name": "x"}], key=lambda r: r["age"])
        od = [OrderedDict(age=3), OrderedDict(age=1)]
        self.assertEqual([r["age"] for r in sorted(od, key=lambda r: r["age"])], [1, 3])

    def test_attr(self):
        ps = [P(i % 4, i) for i in range(16)] + [Q(2)]
        for _ in range(N):
            out = sorted(ps, key=lambda p: p.x)
            self.assertEqual([p.x for p in out], sorted(p.x for p in ps))
        with self.assertRaises(AttributeError):
            sorted([P(1, 2), object()], key=lambda p: p.x)

    def test_fallbacks(self):
        ws = ["pear", "fig", "apple", "kiwi"]
        for _ in range(N // 10):
            self.assertEqual(sorted(ws, key=lambda w: w[-1]), ["apple", "fig", "kiwi", "pear"])
            n = 1
            self.assertEqual(sorted([(1, 2), (0, 3)], key=lambda t: t[n]), [(1, 2), (0, 3)])
            self.assertEqual(
                sorted([(1, 2), (0, 3)], key=lambda t, i=0: t[i]), [(0, 3), (1, 2)]
            )
        with self.assertRaises(IndexError):
            sorted([(1,), (2, 3)], key=lambda t: t[1])
        xs = [(3, "c"), (1, "a"), (2, "b")]
        xs.sort(key=lambda t: t[0])
        self.assertEqual(xs, [(1, "a"), (2, "b"), (3, "c")])

    def test_trace_sees_calls(self):
        calls = []

        def tracer(frame, event, arg):
            if event == "call" and frame.f_code.co_name == "<lambda>":
                calls.append(1)
            return None

        items = [(i, -i) for i in range(5)]
        sys.settrace(tracer)
        try:
            sorted(items, key=lambda t: t[1])
        finally:
            sys.settrace(None)
        self.assertEqual(len(calls), 5)


if __name__ == "__main__":
    unittest.main()
