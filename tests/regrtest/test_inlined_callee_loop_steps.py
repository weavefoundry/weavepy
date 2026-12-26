"""Loops in callees the frame JIT lowers in line with their caller.

An inlined body's `for` loop over a list, tuple or range iterator steps in
line (a string's and a byte string's cursors too), and its `len()` calls
of plain containers run without the general leaf call. These tests check
the loops' items, ends, side effects and errors against the results the
general paths give.
"""

import gc
import unittest

N = 3000


def comp_len(ws):
    return {w: len(w) for w in ws}


def total_len(xs):
    t = 0
    for x in xs:
        t += len(x)
    return t


def collect(xs):
    out = []
    for x in xs:
        out.append(x)
    return out


def first_big(xs, limit):
    for x in xs:
        if x > limit:
            return x
    return None


def last_item(xs):
    x = None
    for x in xs:
        pass
    return x


def pairs(xs):
    return [(a, b) for a in xs for b in xs]


class InlinedLoopTests(unittest.TestCase):
    def run_many(self, f, *args):
        out = None
        for _ in range(N):
            out = f(*args)
        return out

    def test_kinds(self):
        words = ["the", "quick", "brown", "fox", "the"]
        self.assertEqual(self.run_many(comp_len, words), {w: len(w) for w in words})
        self.assertEqual(self.run_many(comp_len, tuple(words)), comp_len(words))
        self.assertEqual(self.run_many(comp_len, "abca"), {"a": 1, "b": 1, "c": 1})
        self.assertEqual(self.run_many(collect, range(5)), [0, 1, 2, 3, 4])
        self.assertEqual(self.run_many(collect, range(10, 0, -3)), [10, 7, 4, 1])
        self.assertEqual(self.run_many(collect, b"ab"), [97, 98])
        self.assertEqual(self.run_many(collect, "h\xe9世"), ["h", "\xe9", "世"])
        self.assertEqual(self.run_many(collect, (1, "a", None)), [1, "a", None])
        self.assertEqual(self.run_many(collect, []), [])
        self.assertEqual(self.run_many(total_len, [[1], (2, 3), "abc", {}, {1}]), 7)

    def test_other_iterables(self):
        def fresh(make):
            out = None
            for _ in range(N):
                out = collect(make())
            return out

        self.assertEqual(fresh(lambda: iter([1, 2])), [1, 2])
        self.assertEqual(fresh(lambda: (x * 2 for x in range(3))), [0, 2, 4])
        self.assertEqual(self.run_many(collect, {"a": 1, "b": 2}), ["a", "b"])
        self.assertEqual(self.run_many(collect, {3}), [3])
        self.assertEqual(fresh(lambda: map(str, [1, 2])), ["1", "2"])
        self.assertEqual(fresh(lambda: reversed([1, 2])), [2, 1])

    def test_early_exit_and_last(self):
        xs = list(range(20))
        self.assertEqual(self.run_many(first_big, xs, 7), 8)
        self.assertIsNone(self.run_many(first_big, xs, 99))
        self.assertEqual(self.run_many(last_item, xs), 19)
        self.assertIsNone(self.run_many(last_item, []))
        self.assertEqual(self.run_many(last_item, "xyz"), "z")

    def test_nested(self):
        self.assertEqual(
            self.run_many(pairs, [1, 2]), [(1, 1), (1, 2), (2, 1), (2, 2)]
        )
        self.assertEqual(self.run_many(pairs, range(2)), [(0, 0), (0, 1), (1, 0), (1, 1)])

    def test_mutation_during_loop(self):
        def grow(xs):
            n = 0
            for x in xs:
                n += 1
                if len(xs) < 6:
                    xs.append(x)
            return n

        for _ in range(N):
            r = grow([1, 2])
        self.assertEqual(r, 6)

        def shrink(xs):
            seen = []
            for x in xs:
                seen.append(x)
                if xs:
                    xs.pop()
            return seen

        for _ in range(N):
            r = shrink([1, 2, 3, 4])
        self.assertEqual(r, [1, 2])

    def test_len_errors(self):
        class L:
            def __len__(self):
                return 3

        class Bad:
            def __len__(self):
                raise ValueError("no len")

        self.assertEqual(self.run_many(total_len, ["ab", L()]), 5)
        with self.assertRaises(ValueError):
            total_len(["ab", Bad()])
        with self.assertRaises(TypeError):
            total_len(["ab", 5])

    def test_released_items(self):
        log = []

        class D:
            def __init__(self, n):
                self.n = n

            def __del__(self):
                log.append(self.n)

        def make_and_loop():
            return last_item([D(1), D(2)]).n

        for _ in range(N):
            self.assertEqual(make_and_loop(), 2)
        gc.collect()
        self.assertEqual(len(log), 2 * N)


if __name__ == "__main__":
    unittest.main()
