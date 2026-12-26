"""`next(it)` in loops over native iterators and adapters.

Compiled code steps a list's, tuple's, range's, string's, dict's or an
`enumerate`'s iterator, and a quiet `zip`, `chain`, `count`, `islice`,
`filter` and the like, in place. Items, exhaustion, defaults, sharing,
mutation during iteration and the truth of filtered items must match
the general call.
"""

import itertools
import unittest

ROUNDS = 200


def drain(it, n):
    out = []
    for _ in range(n):
        out.append(next(it))
    return out


class NextOverIterators(unittest.TestCase):

    def test_sequences(self):
        for _ in range(ROUNDS):
            self.assertEqual(drain(iter([1, 2, 3]), 3), [1, 2, 3])
            self.assertEqual(drain(iter((4, 5)), 2), [4, 5])
            self.assertEqual(drain(iter(range(10, 0, -3)), 4), [10, 7, 4, 1])
            self.assertEqual(drain(iter("h\u00e9\U0001f600!"), 4),
                             ["h", "\u00e9", "\U0001f600", "!"])

    def test_exhaustion_and_default(self):
        for _ in range(ROUNDS):
            it = iter([1])
            self.assertEqual(next(it), 1)
            with self.assertRaises(StopIteration):
                next(it)
            self.assertIsNone(next(it, None))
            it = iter("")
            with self.assertRaises(StopIteration):
                next(it)

    def test_list_grows_while_stepped(self):
        for _ in range(ROUNDS):
            xs = [1]
            it = iter(xs)
            self.assertEqual(next(it), 1)
            xs.append(2)
            self.assertEqual(next(it), 2)
            with self.assertRaises(StopIteration):
                next(it)
            xs.append(3)
            with self.assertRaises(StopIteration):
                next(it)

    def test_enumerate(self):
        for _ in range(ROUNDS):
            e = enumerate("abc", 5)
            self.assertEqual(drain(e, 3), [(5, "a"), (6, "b"), (7, "c")])
            with self.assertRaises(StopIteration):
                next(e)
        big = enumerate([1, 2], 2 ** 63 - 1)
        self.assertEqual(drain(big, 2), [(2 ** 63 - 1, 1), (2 ** 63, 2)])

    def test_enumerate_shares_its_source(self):
        for _ in range(ROUNDS):
            src = iter([1, 2, 3, 4])
            e = enumerate(src)
            self.assertEqual(next(e), (0, 1))
            self.assertEqual(next(src), 2)
            self.assertEqual(next(e), (1, 3))

    def test_dicts(self):
        for _ in range(ROUNDS):
            d = {"a": 1, "b": 2, "c": 3}
            self.assertEqual(drain(iter(d), 3), ["a", "b", "c"])
            self.assertEqual(drain(iter(d.values()), 2), [1, 2])
            self.assertEqual(drain(iter(d.items()), 2), [("a", 1), ("b", 2)])
        d = {"a": 1, "b": 2}
        it = iter(d)
        next(it)
        d["c"] = 3
        with self.assertRaises(RuntimeError):
            next(it)

    def test_zip_chain_count(self):
        for _ in range(ROUNDS):
            z = zip([1, 2], "ab")
            self.assertEqual(drain(z, 2), [(1, "a"), (2, "b")])
            with self.assertRaises(StopIteration):
                next(z)
            c = itertools.chain([1], (2, 3))
            self.assertEqual(drain(c, 3), [1, 2, 3])
            n = itertools.count(5, 2)
            self.assertEqual(drain(n, 3), [5, 7, 9])
            s = itertools.islice(range(100), 2, None, 3)
            self.assertEqual(drain(s, 3), [2, 5, 8])
            r = itertools.repeat("x", 2)
            self.assertEqual(drain(r, 2), ["x", "x"])
            self.assertIsNone(next(r, None))

    def test_zip_strict(self):
        z = zip([1, 2], [3], strict=True)
        self.assertEqual(next(z), (1, 3))
        with self.assertRaises(ValueError):
            next(z)

    def test_filter_truth(self):
        for _ in range(ROUNDS):
            f = filter(None, [0, 1, "", "a", None, 2.5, 0.0, False, True])
            self.assertEqual(drain(f, 4), [1, "a", 2.5, True])
            with self.assertRaises(StopIteration):
                next(f)
            g = filter(bool, (0, 3))
            self.assertEqual(next(g), 3)

    def test_filter_calls_bool(self):
        calls = []

        class T:
            def __init__(self, v):
                self.v = v

            def __bool__(self):
                calls.append(self.v)
                return self.v > 1

        items = [0, T(1), 0, T(2), 5]
        for _ in range(ROUNDS // 10):
            calls.clear()
            f = filter(None, items)
            first = next(f)
            self.assertEqual(first.v, 2)
            self.assertEqual(next(f), 5)
            self.assertEqual(calls, [1, 2])

    def test_compress_and_combinatorics(self):
        for _ in range(ROUNDS):
            c = itertools.compress("abcd", [1, 0, 1, 1])
            self.assertEqual(drain(c, 3), ["a", "c", "d"])
            p = itertools.product("ab", repeat=2)
            self.assertEqual(drain(p, 3), [("a", "a"), ("a", "b"), ("b", "a")])
            k = itertools.combinations(range(3), 2)
            self.assertEqual(drain(k, 3), [(0, 1), (0, 2), (1, 2)])

    def test_mixed_iterators_at_one_site(self):
        def gen():
            yield "g"

        class It:
            def __iter__(self):
                return self

            def __next__(self):
                return "c"

        sources = [iter([1]), iter("s"), enumerate("e"), map(str, [7]),
                   zip("z", "z"), gen(), It(), iter({"k": 0}),
                   itertools.count(), filter(None, [0, 9])]
        expect = [1, "s", (0, "e"), "7", ("z", "z"), "g", "c", "k", 0, 9]
        for _ in range(ROUNDS // 10):
            fresh = [iter([1]), iter("s"), enumerate("e"), map(str, [7]),
                     zip("z", "z"), gen(), It(), iter({"k": 0}),
                     itertools.count(), filter(None, [0, 9])]
            self.assertEqual([next(it) for it in fresh], expect)
        self.assertEqual(len(sources), len(expect))

    def test_next_not_an_iterator(self):
        with self.assertRaises(TypeError):
            next([1, 2])


if __name__ == "__main__":
    unittest.main()
