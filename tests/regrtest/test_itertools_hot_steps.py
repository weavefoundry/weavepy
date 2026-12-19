"""`for` loops, `next()`, `sum()` and `list()` over `islice`, `chain`,
`count`, `cycle`, `zip_longest`, `compress` and `zip(count(), xs)`: the
steps that run no code match the general ones, on plain cursors, nested
adapters, generators, shared iterators and at every end; heap items and
their reference counts survive; a chain that steps itself still works."""

import itertools
import sys
import unittest
from itertools import chain, compress, count, cycle, islice, zip_longest

N = 200


class Box:
    def __init__(self, v):
        self.v = v

    def __repr__(self):
        return f"Box({self.v})"


def loop(it):
    out = []
    for x in it:
        out.append(x)
    return out


def pairs(it):
    out = []
    for a, b in it:
        out.append((a, b))
    return out


class IsliceTests(unittest.TestCase):
    def test_shapes_over_cursors(self):
        xs = list(range(30))
        t = tuple(xs)
        shapes = [
            (0,), (5,), (40,), (3, 9), (3, 3), (9, 3), (0, None), (7, None),
            (0, None, 2), (1, 20, 3), (2, 21, 3), (29, None, 5), (35, None, 2),
            (0, 0), (None,), (None, None, 4),
        ]
        for _ in range(N):
            for args in shapes:
                sl = slice(*args)
                want = xs[sl]
                self.assertEqual(loop(islice(xs, *args)), want, args)
                self.assertEqual(loop(islice(t, *args)), want, args)
                self.assertEqual(loop(islice(range(30), *args)), want, args)
                self.assertEqual(list(islice(xs, *args)), want, args)
                self.assertEqual(sum(islice(range(30), *args)), sum(want), args)

    def test_consumes_skipped_items_before_the_stop(self):
        for _ in range(N):
            it = iter(range(10))
            self.assertEqual(loop(islice(it, 3, 3)), [])
            self.assertEqual(next(it), 3)
            it = iter([0, 1, 2, 3, 4, 5, 6, 7])
            self.assertEqual(loop(islice(it, 1, 6, 2)), [1, 3, 5])
            self.assertEqual(list(it), [6, 7])
            it = iter(range(4))
            self.assertEqual(loop(islice(it, 2, 9)), [2, 3])
            self.assertEqual(list(it), [])

    def test_next_and_shared_cursor(self):
        for _ in range(N):
            xs = [Box(i) for i in range(8)]
            it = iter(xs)
            a = islice(it, 2, None)
            self.assertIs(next(a), xs[2])
            self.assertIs(next(it), xs[3])
            self.assertIs(next(a), xs[4])
            self.assertEqual(next(islice(xs, 9, None), "end"), "end")
            self.assertIs(next(islice(xs, 4, None)), xs[4])

    def test_over_other_adapters(self):
        xs = list(range(6))
        for _ in range(N):
            self.assertEqual(loop(islice(chain(xs, xs), 3, 10)), [3, 4, 5, 0, 1, 2, 3])
            self.assertEqual(loop(islice(count(), 5)), [0, 1, 2, 3, 4])
            self.assertEqual(loop(islice(count(10, -3), 1, 4)), [7, 4, 1])
            self.assertEqual(loop(islice(count(2.5), 2)), [2.5, 3.5])
            self.assertEqual(loop(islice(cycle(xs[:3]), 2, 9)), [2, 0, 1, 2, 0, 1, 2])
            self.assertEqual(loop(islice(cycle([]), 3)), [])
            self.assertEqual(sum(islice(cycle(xs[:3]), 12)), 12)
            self.assertEqual(sum(islice(count(), 100)), 4950)
            self.assertEqual(loop(islice(islice(xs, 1, None), 1, 4)), [2, 3, 4])
            self.assertEqual(loop(islice((x * x for x in xs), 1, 4)), [1, 4, 9])
            self.assertEqual(loop(islice(map(str, xs), 2, 4)), ["2", "3"])

    def test_big_counter_and_overflow(self):
        big = sys.maxsize - 2
        self.assertEqual(
            loop(islice(count(big), 5)), [big, big + 1, big + 2, big + 3, big + 4]
        )
        self.assertEqual(
            pairs(zip(count(big), "abcde")),
            [(big + i, c) for i, c in enumerate("abcde")],
        )

    def test_heap_items_keep_their_counts(self):
        xs = [Box(i) for i in range(12)]
        before = [sys.getrefcount(x) for x in xs]
        for _ in range(N):
            loop(islice(xs, 2, 11, 3))
            loop(chain(xs, xs))
            loop(islice(cycle(xs), 30))
            pairs(zip_longest(xs, xs[:5]))
            pairs(zip(count(), xs))
            loop(compress(xs, [1, 0] * 6))
        self.assertEqual([sys.getrefcount(x) for x in xs], before)


class ChainCountCycleTests(unittest.TestCase):
    def test_chain_loops(self):
        xs, t = [1, 2, 3], ("a", "b")
        for _ in range(N):
            self.assertEqual(loop(chain(xs, t, [], range(2))), [1, 2, 3, "a", "b", 0, 1])
            self.assertEqual(loop(chain()), [])
            self.assertEqual(loop(chain([], [])), [])
            self.assertEqual(loop(chain.from_iterable([xs, t])), [1, 2, 3, "a", "b"])
            self.assertEqual(loop(chain(xs, (c for c in "xy"))), [1, 2, 3, "x", "y"])
            self.assertEqual(loop(chain("ab", {"k": 1}, {7})), ["a", "b", "k", 7])
            self.assertEqual(sum(chain(xs, xs)), 12)
            self.assertEqual(loop(enumerate(chain(xs, t)))[-1], (4, "b"))

    def test_chain_list_grows_while_looping(self):
        xs = [0]
        out = []
        for x in chain(xs, [99]):
            out.append(x)
            if x < 5:
                xs.append(x + 1)
        self.assertEqual(out, [0, 1, 2, 3, 4, 5, 99])

    def test_chain_that_steps_itself(self):
        def sources():
            yield [1, 2]
            yield islice(c, 0)
            yield [3]

        c = chain.from_iterable(sources())
        self.assertEqual(loop(c), [1, 2, 3])

    def test_count_and_cycle_next(self):
        for _ in range(N):
            c = count(5, 2)
            self.assertEqual([next(c) for _ in range(4)], [5, 7, 9, 11])
            cy = cycle("ab")
            self.assertEqual([next(cy) for _ in range(5)], list("ababa"))
            cy = cycle(iter([Box(1)]))
            a, b = next(cy), next(cy)
            self.assertIs(a, b)

    def test_break_then_resume(self):
        it = chain(range(5), range(5))
        for x in it:
            if x == 3:
                break
        self.assertEqual(loop(it), [4, 0, 1, 2, 3, 4])
        it = islice(count(), 2, None, 3)
        for x in it:
            if x > 6:
                break
        self.assertEqual(next(it), 11)


class PairTests(unittest.TestCase):
    def test_zip_longest(self):
        xs, ys = [1, 2, 3, 4], ["a", "b"]
        for _ in range(N):
            self.assertEqual(
                pairs(zip_longest(xs, ys)), [(1, "a"), (2, "b"), (3, None), (4, None)]
            )
            self.assertEqual(
                pairs(zip_longest(ys, xs, fillvalue=0)),
                [("a", 1), ("b", 2), (0, 3), (0, 4)],
            )
            self.assertEqual(list(zip_longest(xs, xs)), [(x, x) for x in xs])
            self.assertEqual(pairs(zip_longest([], [])), [])
            it = iter(xs)
            self.assertEqual(pairs(zip_longest(it, it)), [(1, 2), (3, 4)])
            self.assertEqual(
                pairs(zip_longest(xs, (y for y in ys))),
                [(1, "a"), (2, "b"), (3, None), (4, None)],
            )
            rows = list(zip_longest(xs, xs))
            self.assertIsNot(rows[0], rows[1])

    def test_zip_with_count(self):
        xs = ["a", "b", "c"]
        for _ in range(N):
            self.assertEqual(pairs(zip(count(), xs)), [(0, "a"), (1, "b"), (2, "c")])
            self.assertEqual(pairs(zip(xs, count(1))), [("a", 1), ("b", 2), ("c", 3)])
            self.assertEqual(list(zip(count(3, 3), xs)), [(3, "a"), (6, "b"), (9, "c")])
            self.assertEqual(dict(zip(xs, count())), {"a": 0, "b": 1, "c": 2})
            c = count()
            self.assertEqual(pairs(zip(c, xs)), [(0, "a"), (1, "b"), (2, "c")])
            # The counter was stepped once more, finding the list's end.
            self.assertEqual(next(c), 4)
            c = count()
            self.assertEqual(pairs(zip(xs, c)), [("a", 0), ("b", 1), ("c", 2)])
            self.assertEqual(next(c), 3)
            self.assertEqual(pairs(zip(count(0.5), xs))[0], (0.5, "a"))

    def test_compress(self):
        xs = list("abcdef")
        for _ in range(N):
            self.assertEqual(loop(compress(xs, [1, 0, 1, 0, 1, 1])), list("acef"))
            self.assertEqual(loop(compress(xs, [True, False, None, 0, 2])), ["a", "e"])
            self.assertEqual(loop(compress(xs, (0,) * 6)), [])
            self.assertEqual(loop(compress(xs, [[], [0], "", "x"])), ["b", "d"])
            self.assertEqual(list(compress(tuple(xs), [1] * 9)), xs)
            self.assertEqual(loop(compress(xs, (i % 2 for i in range(6)))), list("bdf"))
            it = iter(xs)
            self.assertEqual(loop(compress(it, it)), ["a", "c", "e"])

    def test_compress_selector_with_bool_method(self):
        class Flag:
            def __init__(self, v):
                self.v = v

            def __bool__(self):
                return self.v

        sel = [Flag(True), Flag(False), 1, Flag(True)]
        self.assertEqual(loop(compress("wxyz", sel)), ["w", "y", "z"])


class TraceTests(unittest.TestCase):
    def test_loops_under_a_trace_hook(self):
        lines = []

        def tracer(frame, event, arg):
            if event == "line":
                lines.append(frame.f_lineno)
            return tracer

        def body():
            total = 0
            for x in islice(chain([1, 2], [3]), 1, None):
                total += x
            for a, b in zip(count(), "ab"):
                total += a
            return total

        sys.settrace(tracer)
        try:
            got = body()
        finally:
            sys.settrace(None)
        self.assertEqual(got, 6)
        self.assertGreater(len(lines), 6)


if __name__ == "__main__":
    unittest.main()
