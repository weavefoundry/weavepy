"""Native adapters (`map`, `filter`, `itertools.groupby`, `min`/`max`
keys) calling a lambda that reads one part of its argument
(`lambda w: w[0]`, `lambda r: r["k"]`, `lambda p: p.x`): the part read
directly matches the call, on strings (ASCII and not), tuples, lists,
dicts and instances; misses and other types take the full call and raise
what it raises; a trace hook still sees every call."""

import itertools
import sys
import unittest

N = 300


class P:
    def __init__(self, x):
        self.x = x

    @property
    def doubled(self):
        return self.x * 2


class LambdaPartCallbackTests(unittest.TestCase):
    def test_groupby_first_letter(self):
        words = sorted("apple avocado banana blueberry cherry cranberry date".split())
        want = [("a", 2), ("b", 2), ("c", 2), ("d", 1)]
        for _ in range(N):
            got = [(k, len(list(g))) for k, g in itertools.groupby(words, key=lambda w: w[0])]
            self.assertEqual(got, want)
            self.assertEqual(
                [k for k, _ in itertools.groupby(words, key=lambda w: w[-1])],
                [w[-1] for w in words if True][:1]
                + [
                    b[-1]
                    for a, b in zip(words, words[1:])
                    if a[-1] != b[-1]
                ],
            )

    def test_map_shapes(self):
        rows = [{"k": i, "v": -i} for i in range(10)]
        pairs = [(i, str(i)) for i in range(10)]
        ps = [P(i) for i in range(10)]
        for _ in range(N):
            self.assertEqual(list(map(lambda r: r["k"], rows)), list(range(10)))
            self.assertEqual(list(map(lambda t: t[1], pairs)), [str(i) for i in range(10)])
            self.assertEqual(list(map(lambda t: t[-2], pairs)), list(range(10)))
            self.assertEqual(list(map(lambda p: p.x, ps)), list(range(10)))
            self.assertEqual(list(map(lambda p: p.doubled, ps)), [2 * i for i in range(10)])
            self.assertEqual(list(map(lambda s: s[1], ["ab", "éü", "日本"])), ["b", "ü", "本"])

    def test_filter_and_minmax(self):
        rows = [{"ok": i % 3 == 0, "n": i} for i in range(12)]
        for _ in range(N):
            self.assertEqual([r["n"] for r in filter(lambda r: r["ok"], rows)], [0, 3, 6, 9])
            self.assertEqual(max(rows, key=lambda r: r["n"])["n"], 11)
            self.assertEqual(min(["bb", "a", "ccc"], key=lambda s: s[0]), "a")

    def test_misses_raise(self):
        with self.assertRaises(KeyError):
            list(map(lambda r: r["k"], [{"k": 1}, {}]))
        with self.assertRaises(IndexError):
            list(map(lambda s: s[3], ["abcd", "ab"]))
        with self.assertRaises(AttributeError):
            list(map(lambda p: p.x, [P(1), object()]))
        with self.assertRaises(TypeError):
            list(map(lambda t: t[0], [(1,), 5]))

    def test_trace_sees_calls(self):
        calls = []

        def tracer(frame, event, arg):
            if event == "call" and frame.f_code.co_name == "<lambda>":
                calls.append(1)
            return None

        sys.settrace(tracer)
        try:
            list(map(lambda t: t[0], [(1,), (2,), (3,)]))
        finally:
            sys.settrace(None)
        self.assertEqual(len(calls), 3)


if __name__ == "__main__":
    unittest.main()
