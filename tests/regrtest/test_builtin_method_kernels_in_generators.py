"""Builtin methods called on exact `str`, `list`, `dict` and `set` values
inside generator, coroutine and async generator bodies: results, effects
made exactly once, and errors raised at the right item (caught in the
body, or propagating to the consumer with the generator finished), in
loops long enough for every tier."""

import asyncio
import unittest

N = 3000
WORDS = "the quick brown fox jumps over the lazy dog".split()


class BuiltinMethodKernelsInGenerators(unittest.TestCase):
    def test_str_methods(self):
        want = " ".join(w.upper() for w in WORDS)
        for _ in range(N):
            self.assertEqual(" ".join(w.upper() for w in WORDS), want)
            self.assertEqual(list(w.strip("t") for w in WORDS)[0], "he")
            self.assertEqual(sum(w.count("o") for w in WORDS), 4)
            self.assertEqual(max(w.find("o") for w in WORDS), 2)

    def test_effects_once(self):
        for _ in range(N):
            out = []
            list(out.append(w) for w in WORDS)
            self.assertEqual(out, WORDS)
            d = {}
            list(d.setdefault(w[0], w) for w in WORDS)
            self.assertEqual(d["t"], "the")
            s = set()
            list(s.add(len(w)) for w in WORDS)
            self.assertEqual(s, {3, 4, 5})

    def test_raise_propagates(self):
        for _ in range(N):
            d = {"a": 1, "b": 2}
            g = (d.pop(k) for k in ["a", "x", "b"])
            self.assertEqual(next(g), 1)
            with self.assertRaises(KeyError):
                next(g)
            # (The generator is finished; the failed pop changed nothing.)
            self.assertEqual(list(g), [])
            self.assertEqual(d, {"b": 2})

    def test_raise_through_consumer(self):
        for _ in range(N):
            items = [[1], [], [2]]
            with self.assertRaises(IndexError):
                list(x.pop() for x in items)
            self.assertEqual(items, [[], [], [2]])
            with self.assertRaisesRegex(ValueError, "substring not found"):
                " ".join(str(w.index("o")) for w in WORDS)

    def test_raise_caught_in_body(self):
        def gen(seq):
            for s in seq:
                try:
                    yield s.index("o")
                except ValueError:
                    yield -1

        for _ in range(N):
            self.assertEqual(list(gen(WORDS)), [-1, -1, 2, 1, -1, 0, -1, -1, 1])

    def test_list_methods_on_stack_receiver(self):
        def gen(rows):
            for r in rows:
                yield r[0].count(1)
                r[1].append(len(r[0]))

        for _ in range(N):
            rows = [([1, 1, 2], []), ([1], [])]
            self.assertEqual(list(gen(rows)), [2, 1])
            self.assertEqual(rows[0][1], [3])
            self.assertEqual(rows[1][1], [1])

    def test_coroutine_and_async_generator(self):
        async def co(words):
            out = []
            for w in words:
                out.append(w.upper())
                try:
                    out.append(str(w.index("q")))
                except ValueError:
                    pass
            return out

        async def agen(words):
            for w in words:
                yield w.lower()

        async def main():
            got = await co(WORDS)
            low = [w async for w in agen(["A", "B"])]
            return got, low

        for _ in range(N // 30):
            got, low = asyncio.run(main())
            self.assertEqual(got[:3], ["THE", "QUICK", "0"])
            self.assertEqual(low, ["a", "b"])


if __name__ == "__main__":
    unittest.main()
