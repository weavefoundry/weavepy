"""Adapters over adapters (``islice(map(f, chain(a, b)))``) and their callbacks:
what each step takes, calls, and leaves behind."""

import collections
import functools
import itertools
import unittest


def windowed(seq, n, fillvalue=None, step=1):
    iterator = iter(seq)
    window = collections.deque(itertools.islice(iterator, n), maxlen=n)
    if not window:
        return
    if len(window) < n:
        yield tuple(window) + ((fillvalue,) * (n - len(window)))
        return
    yield tuple(window)
    padding = (fillvalue,) * (n - 1 if step >= n else step - 1)
    filler = map(window.append, itertools.chain(iterator, padding))
    for _ in itertools.islice(filler, step - 1, None, step):
        yield tuple(window)


def take(n, iterable):
    return list(itertools.islice(iterable, n))


def unique(iterable):
    seen = set()
    for x in itertools.filterfalse(seen.__contains__, iterable):
        seen.add(x)
        yield x


class Recipes(unittest.TestCase):
    def test_windowed(self):
        for _ in range(150):
            self.assertEqual(
                list(windowed(range(6), 3)),
                [(0, 1, 2), (1, 2, 3), (2, 3, 4), (3, 4, 5)],
            )
            self.assertEqual(
                list(windowed([1, 2, 3, 4, 5], 3, fillvalue="!", step=2)),
                [(1, 2, 3), (3, 4, 5)],
            )
            self.assertEqual(
                list(windowed([1, 2, 3, 4], 3, step=2)), [(1, 2, 3), (3, 4, None)]
            )
            self.assertEqual(list(windowed([1, 2], 3)), [(1, 2, None)])

    def test_chunked(self):
        for _ in range(150):
            chunks = iter(functools.partial(take, 3, iter(range(8))), [])
            self.assertEqual(list(chunks), [[0, 1, 2], [3, 4, 5], [6, 7]])

    def test_unique(self):
        for _ in range(150):
            self.assertEqual(list(unique(v % 4 for v in range(30))), [0, 1, 2, 3])
            self.assertEqual(list(unique([3, 1, 3, 2, 1])), [3, 1, 2])
        with self.assertRaises(TypeError):
            list(unique(iter([1, [2]])))


class Order(unittest.TestCase):
    def test_a_call_that_declines_keeps_its_item(self):
        # `str.upper` runs in place until an item isn't a string.
        class Loud(str):
            def __str__(self):
                return "loud"

        items = ["a", "b", 3, "c", Loud("d")]
        for _ in range(100):
            it = map(str.upper, itertools.chain(items, ["e"]))
            self.assertEqual([next(it), next(it)], ["A", "B"])
            with self.assertRaises(TypeError):
                next(it)
            self.assertEqual(list(it), ["C", "D", "E"])

    def test_a_callback_that_raises(self):
        def f(x):
            if x == 2:
                raise ValueError(x)
            return x

        for _ in range(100):
            source = iter(range(5))
            it = itertools.islice(map(f, itertools.chain(source, [9])), 0, None, 1)
            self.assertEqual([next(it), next(it)], [0, 1])
            with self.assertRaises(ValueError):
                next(it)
            # (The islice is over; the source stands past the item.)
            self.assertEqual(list(it), [])
            self.assertEqual(list(source), [3, 4])

    def test_the_islice_reaches_its_stop(self):
        for _ in range(100):
            source = iter(range(10))
            it = itertools.islice(map(abs, itertools.chain(source)), 1, 6, 2)
            self.assertEqual(list(it), [1, 3, 5])
            self.assertEqual(next(source), 6)
            source = iter(range(3))
            it = itertools.islice(source, 5)
            self.assertEqual(list(it), [0, 1, 2])
            self.assertEqual(list(it), [])

    def test_an_adapter_that_steps_itself(self):
        for _ in range(100):
            left = [3]

            def f(x):
                if left[0]:
                    left[0] -= 1
                    return (x, next(it, None))
                return x

            it = map(f, itertools.chain(range(6)))
            self.assertEqual(list(it), [(0, (1, (2, 3))), 4, 5])

    def test_items_die_after_their_call(self):
        log = []

        class Item:
            def __init__(self, n):
                self.n = n

            def __del__(self):
                log.append(("del", self.n))

        def source():
            for n in range(3):
                yield Item(n)

        def number(x):
            log.append(("call", x.n))
            return x.n

        for f in (number, lambda x: x.n, functools.partial(getattr, name="n")):
            if isinstance(f, functools.partial):
                f = functools.partial(number)
            for _ in range(60):
                log.clear()
                for n in map(f, itertools.chain(source())):
                    log.append(("got", n))
                    x = None
                dels = [n for kind, n in log if kind == "del"]
                self.assertEqual(dels, [0, 1, 2])
                self.assertLess(log.index(("del", 0)), log.index(("got", 1)))


class Callbacks(unittest.TestCase):
    def test_partials(self):
        def f(a, b=2, c=3, d=4, e=5):
            return (a, b, c, d, e)

        for _ in range(100):
            it = iter(functools.partial(f, 1), None)
            self.assertEqual(next(it), (1, 2, 3, 4, 5))
            it = map(functools.partial(f, 1, 9), itertools.chain([7], [8]))
            self.assertEqual(list(it), [(1, 9, 7, 4, 5), (1, 9, 8, 4, 5)])
            it = map(functools.partial(f, c=0), [7])
            self.assertEqual(list(it), [(7, 2, 0, 4, 5)])
            it = iter(functools.partial(f), None)
            with self.assertRaises(TypeError):
                next(it)

    def test_the_methods_of_a_deque(self):
        for _ in range(100):
            d = collections.deque(maxlen=2)
            got = list(map(d.append, itertools.chain("ab", "c")))
            self.assertEqual((got, list(d)), ([None] * 3, ["b", "c"]))
            self.assertEqual(tuple(d), ("b", "c"))
            self.assertEqual(list(map(d.count, "bbz")), [1, 1, 0])

    def test_membership_as_a_predicate(self):
        class Key:
            def __init__(self, n):
                self.n = n

            def __hash__(self):
                return hash(self.n)

            def __eq__(self, other):
                return self.n == getattr(other, "n", other)

        for box in ({1, 2}, frozenset([1, 2]), {1: 0, 2: 0}, [1, 2], (1, 2)):
            for _ in range(60):
                self.assertEqual(list(filter(box.__contains__, (n for n in range(5)))), [1, 2])
                self.assertEqual(
                    list(itertools.filterfalse(box.__contains__, itertools.chain(range(4)))),
                    [0, 3],
                )
                keys = [Key(1), 2, Key(7), 3]
                kept = list(filter(box.__contains__, itertools.chain(keys)))
                self.assertEqual(kept, [keys[0], 2])
                self.assertEqual(
                    list(itertools.takewhile(box.__contains__, iter([1, 2, 3, 1]))), [1, 2]
                )

    def test_subclasses_with_iterators_of_their_own(self):
        class Backwards(collections.deque):
            def __iter__(self):
                return reversed(self)

        for _ in range(100):
            d = Backwards([1, 2, 3])
            self.assertEqual((tuple(d), list(d)), ((3, 2, 1), [3, 2, 1]))


if __name__ == "__main__":
    unittest.main()
