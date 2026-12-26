"""`itertools.chain` over `map` and `filter` sources, consumed whole.

`list(chain(map(f, xs), map(g, ys)))` drains each `map` or `filter` source
as `list(map(f, xs))` drains one, in place of a general step per item.
These tests pin the order of items and of callback calls, what a raise
part-way leaves behind, a chain that was stepped before it is drained,
and chains that share or contain one another.
"""

import itertools
import unittest
from operator import attrgetter, itemgetter

N = 300


class Point:
    def __init__(self, x):
        self.x = x


def double(v):
    return v * 2


class ChainOverAdapters(unittest.TestCase):
    def test_order_of_items(self):
        pairs = [(i, -i) for i in range(N)]
        points = [Point(i) for i in range(N)]
        got = list(
            itertools.chain(
                map(itemgetter(0), pairs),
                [("plain",)],
                map(attrgetter("x"), points),
                filter(None, range(5)),
                (v for v in "ab"),
                map(double, range(3)),
                map(str.upper, ["x", "y"]),
                filter(str.isdigit, ["1", "a", "2"]),
            )
        )
        want = (
            list(range(N))
            + [("plain",)]
            + list(range(N))
            + [1, 2, 3, 4, "a", "b", 0, 2, 4, "X", "Y", "1", "2"]
        )
        self.assertEqual(got, want)

    def test_other_consumers(self):
        pairs = [(i, -i) for i in range(N)]
        make = lambda: itertools.chain(map(itemgetter(0), pairs), map(itemgetter(1), pairs))  # noqa: E731
        for _ in range(30):
            self.assertEqual(sum(make()), 0)
            self.assertEqual(tuple(make())[N - 1 : N + 2], (N - 1, 0, -1))
            self.assertEqual(len(set(make())), 2 * N - 1)
            self.assertEqual(sorted(make())[0], 1 - N)
            self.assertEqual(max(make()), N - 1)
            self.assertEqual([v for v in make()][:3], [0, 1, 2])
            self.assertEqual(
                list(itertools.chain.from_iterable([map(double, [1, 2]), map(double, [3])])),
                [2, 4, 6],
            )
            self.assertEqual(list(itertools.islice(make(), N - 1, N + 1)), [N - 1, 0])

    def test_order_of_calls(self):
        log = []

        def note(tag):
            def f(v):
                log.append((tag, v))
                return v

            return f

        def keep(v):
            log.append(("keep", v))
            return v % 2

        got = list(itertools.chain(map(note("a"), [1, 2]), filter(keep, [3, 4, 5]), map(note("b"), [6])))
        self.assertEqual(got, [1, 2, 3, 5, 6])
        self.assertEqual(
            log,
            [("a", 1), ("a", 2), ("keep", 3), ("keep", 4), ("keep", 5), ("b", 6)],
        )

    def test_a_raise_part_way(self):
        def boom(v):
            if v == 3:
                raise KeyError(v)
            return v * 2

        chain = itertools.chain(map(boom, [1, 3, 4]), [8], map(boom, [5]))
        with self.assertRaises(KeyError):
            list(chain)
        self.assertEqual(list(chain), [8, 8, 10])
        self.assertEqual(list(chain), [])

        def stops(v):
            if v == 2:
                raise StopIteration
            return v

        self.assertEqual(list(itertools.chain(map(stops, [1, 2, 3]), [9])), [1, 9])

    def test_stepped_then_drained(self):
        pairs = [(i,) for i in range(6)]
        chain = itertools.chain(map(itemgetter(0), pairs), map(itemgetter(0), pairs))
        self.assertEqual((next(chain), next(chain)), (0, 1))
        self.assertEqual(list(chain), [2, 3, 4, 5, 0, 1, 2, 3, 4, 5])
        first = map(double, [1, 2, 3])
        chain = itertools.chain(first, [7])
        self.assertEqual(next(first), 2)
        self.assertEqual(list(chain), [4, 6, 7])
        self.assertEqual(list(first), [])

    def test_shared_and_nested(self):
        shared = map(double, range(4))
        chain = itertools.chain(shared, shared, [9])
        self.assertEqual(list(chain), [0, 2, 4, 6, 9])
        inner = itertools.chain(map(double, [1]), [5])
        outer = itertools.chain(inner, map(double, [2]), inner)
        self.assertEqual(list(outer), [2, 5, 4])
        source = iter([1, 2, 3, 4])
        chain = itertools.chain(map(double, source), map(str, source))
        self.assertEqual(list(chain), [2, 4, 6, 8])
        empty = itertools.chain(map(double, []), filter(None, []), map(double, ()))
        self.assertEqual(list(empty), [])


class Flaky:
    """An iterator over 1..5 whose second step raises `KeyError`."""

    def __init__(self):
        self.i = 0

    def __iter__(self):
        return self

    def __next__(self):
        self.i += 1
        if self.i == 2:
            raise KeyError("flaky")
        if self.i > 5:
            raise StopIteration
        return self.i


def boom(v):
    if v == 2:
        raise KeyError(v)
    return v


def consume(it, how):
    """What `it` gives before it raises, consumed one of three ways."""
    got = []
    try:
        if how == "for":
            for v in it:
                got.append(v)
        elif how == "list":
            got = list(it)
        else:
            while True:
                got.append(next(it))
    except KeyError:
        got.append("KeyError")
    except StopIteration:
        pass
    return got


class AfterASourceRaises(unittest.TestCase):
    """An adapter whose source (or callback) raised: most go on from the
    next item when stepped again; a few are over for good."""

    def check(self, make, first, rest):
        for how in ("for", "list", "next"):
            it = make()
            got = consume(it, how)
            if how == "list":
                self.assertEqual(got, ["KeyError"], how)
            else:
                self.assertEqual(got, first + ["KeyError"], how)
            self.assertEqual(list(it), rest, how)

    def test_chain(self):
        self.check(lambda: itertools.chain(Flaky(), [9]), [1], [3, 4, 5, 9])
        self.check(lambda: itertools.chain([0], Flaky(), [9]), [0, 1], [3, 4, 5, 9])
        self.check(lambda: itertools.chain(map(boom, [1, 2, 3]), [9]), [1], [3, 9])
        self.check(lambda: itertools.chain(filter(boom, [1, 2, 3]), [9]), [1], [3, 9])
        self.check(lambda: itertools.chain.from_iterable([Flaky(), [9]]), [1], [3, 4, 5, 9])

    def test_chain_whose_sources_raise(self):
        def sources():
            yield [1]
            raise KeyError("sources")

        self.check(lambda: itertools.chain.from_iterable(sources()), [1], [])
        chain = itertools.chain([1], 5, [2])
        with self.assertRaises(TypeError):
            list(chain)
        self.assertEqual(list(chain), [])

    def test_adapters_that_go_on(self):
        self.check(lambda: zip(Flaky(), range(10)), [(1, 0)], [(3, 1), (4, 2), (5, 3)])
        self.check(lambda: zip(range(10), Flaky()), [(0, 1)], [(2, 3), (3, 4), (4, 5)])
        self.check(lambda: enumerate(Flaky()), [(0, 1)], [(1, 3), (2, 4), (3, 5)])
        self.check(lambda: map(str, Flaky()), ["1"], ["3", "4", "5"])
        self.check(lambda: filter(None, Flaky()), [1], [3, 4, 5])
        self.check(lambda: itertools.accumulate(Flaky()), [1], [4, 8, 13])
        self.check(lambda: itertools.compress(Flaky(), [1] * 5), [1], [3, 4, 5])
        self.check(lambda: itertools.takewhile(lambda v: v < 5, Flaky()), [1], [3, 4])
        self.check(lambda: itertools.dropwhile(lambda v: v < 1, Flaky()), [1], [3, 4, 5])
        self.check(lambda: itertools.filterfalse(lambda v: v > 4, Flaky()), [1], [3, 4])
        self.check(lambda: itertools.starmap(boom, [(1,), (2,), (3,)]), [1], [3])
        self.check(lambda: itertools.tee(Flaky())[0], [1], [3, 4, 5])

    def test_adapters_that_end(self):
        self.check(lambda: itertools.islice(Flaky(), 10), [1], [])
        self.check(lambda: itertools.islice(Flaky(), 0, 10, 2), [1], [])
        self.check(lambda: itertools.islice(itertools.cycle(Flaky()), 8), [1], [])
        self.check(lambda: itertools.pairwise(Flaky()), [], [])
        self.check(lambda: itertools.batched(Flaky(), 2), [], [])
        self.check(lambda: itertools.zip_longest(Flaky(), [7]), [(1, 7)], [])
        self.check(lambda: itertools.zip_longest([7, 8, 9], Flaky()), [(7, 1)], [])


if __name__ == "__main__":
    unittest.main()
