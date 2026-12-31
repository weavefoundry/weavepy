"""Native iterators stacked on each other: chains of chains, zips of chains,
tees, groups, and filters of them, compared with the same thing written as
generators, whatever takes the items and wherever the sources end."""

import collections
import gc
import itertools as it
import random
import unittest
import weakref


# The same adapters as plain generators.

def g_chain(*sources):
    for s in sources:
        yield from s


def g_islice(s, a, b, c):
    s = iter(s)
    at = 0
    want = a
    while True:
        while at < want:
            try:
                next(s)
            except StopIteration:
                return
            at += 1
        if b is not None and at >= b:
            return
        try:
            v = next(s)
        except StopIteration:
            return
        at += 1
        want = at - 1 + c
        if b is not None:
            want = min(want, b)
        yield v


def g_zip(*sources):
    sources = [iter(s) for s in sources]
    while True:
        row = []
        for s in sources:
            try:
                row.append(next(s))
            except StopIteration:
                return
        yield tuple(row)


def g_longest(*sources):
    sources = [iter(s) for s in sources]
    left = len(sources)
    while True:
        row = []
        for i, s in enumerate(sources):
            if s is None:
                row.append("-")
                continue
            try:
                row.append(next(s))
            except StopIteration:
                left -= 1
                if not left:
                    return
                sources[i] = None
                row.append("-")
        yield tuple(row)


def g_enumerate(s, start):
    n = start
    for v in s:
        yield n, v
        n += 1


def g_filter(s, want):
    for v in s:
        if bool(v) == want:
            yield v


def g_pairwise(s):
    s = iter(s)
    try:
        old = next(s)
    except StopIteration:
        return
    for new in s:
        yield old, new
        old = new


def g_compress(s, t):
    s, t = iter(s), iter(t)
    while True:
        try:
            v = next(s)
            keep = next(t)
        except StopIteration:
            return
        if keep:
            yield v


def g_takewhile(f, s):
    for v in s:
        if not f(v):
            return
        yield v


def g_map(f, s):
    for v in s:
        yield f(v)


def g_groups(s):
    group = None
    for v in s:
        k = bool(v)
        if group is not None and group[0] == k:
            group[1].append(v)
        else:
            if group is not None:
                yield group[0], tuple(group[1])
            group = (k, [v])
    if group is not None:
        yield group[0], tuple(group[1])


def not_last(v):
    return v != 7


def calls(v):
    return len(str(v)) > 0 and str(v)


class Steps:
    """An iterator whose steps are Python's."""

    def __init__(self, items):
        self.items = list(items)
        self.at = 0

    def __iter__(self):
        return self

    def __next__(self):
        if self.at >= len(self.items):
            raise StopIteration
        self.at += 1
        return self.items[self.at - 1]


def leaf(rnd):
    """Two equal iterators over a few items."""
    n = rnd.choice((0, 1, 1, 2, 3, 5))
    items = [rnd.choice((0, 1, 2, 7, "", "a", None, 2.5, (), (1,)))
             for _ in range(n)]
    kind = rnd.randrange(14)
    if kind == 0:
        return iter(items), iter(items)
    if kind == 1:
        return iter(tuple(items)), iter(items)
    if kind == 2:
        return iter(range(n)), iter(range(n))
    if kind == 3:
        return reversed(items), iter(items[::-1])
    if kind == 4:
        return iter(dict.fromkeys(items)), iter(list(dict.fromkeys(items)))
    if kind == 5:
        d = {i: v for i, v in enumerate(items)}
        return iter(d.items()), iter(list(d.items()))
    if kind == 6:
        d = {i: v for i, v in enumerate(items)}
        return iter(d.values()), iter(items)
    if kind == 7:
        return enumerate(items), iter(list(enumerate(items)))
    if kind == 8:
        return iter("abc"[:n]), iter(list("abc"[:n]))
    if kind == 9:
        return (v for v in items), iter(items)
    if kind == 10:
        return Steps(items), iter(items)
    if kind == 11:
        return iter(collections.deque(items)), iter(items)
    if kind == 12:
        return it.repeat(3, n), iter([3] * n)
    return iter(bytes(range(n))), iter(range(n))


def build(rnd, depth):
    """A native iterator and the generator that gives the same items."""
    if depth == 0 or rnd.random() < 0.15:
        return leaf(rnd)
    kind = rnd.randrange(15)
    a, ga = build(rnd, depth - 1)
    if kind in (0, 1, 2):
        b, gb = build(rnd, depth - 1)
        if kind == 0:
            return it.chain(a, b), g_chain(ga, gb)
        if kind == 1:
            return it.chain.from_iterable([a, [1, 2], b]), \
                g_chain(ga, [1, 2], gb)
        return it.chain.from_iterable({1: a, 2: b}.values()), g_chain(ga, gb)
    if kind == 3:
        x, y, z = rnd.randrange(3), rnd.choice((None, 2, 4)), \
            rnd.randrange(1, 3)
        return it.islice(a, x, y, z), g_islice(ga, x, y, z)
    if kind == 4:
        b, gb = build(rnd, depth - 1)
        return zip(a, b), g_zip(ga, gb)
    if kind == 5:
        b, gb = build(rnd, depth - 1)
        c, gc_ = build(rnd, depth - 1)
        return zip(a, b, c), g_zip(ga, gb, gc_)
    if kind == 6:
        b, gb = build(rnd, depth - 1)
        return it.zip_longest(a, b, fillvalue="-"), g_longest(ga, gb)
    if kind == 7:
        return enumerate(a, 5), g_enumerate(ga, 5)
    if kind == 8:
        return filter(None, a), g_filter(ga, True)
    if kind == 9:
        return it.filterfalse(None, a), g_filter(ga, False)
    if kind == 10:
        return it.pairwise(a), g_pairwise(ga)
    if kind == 11:
        b, gb = build(rnd, depth - 1)
        return it.compress(a, b), g_compress(ga, gb)
    if kind == 12:
        return it.takewhile(not_last, a), g_takewhile(not_last, ga)
    if kind == 13:
        f = rnd.choice((str, repr, calls, type))
        return map(f, a), g_map(f, ga)
    return ((k, tuple(g)) for k, g in it.groupby(a, bool)), g_groups(ga)


def take_loop(x):
    out = []
    for v in x:
        out.append(v)
    return out


def take_pairs(x):
    out = []
    for a, b in x:
        out.append((a, b))
    return out


def take_next(x):
    out = []
    end = object()
    while (v := next(x, end)) is not end:
        out.append(v)
    return out


def take_some(x):
    out = [v for _, v in zip(range(3), x)]
    out += x
    return out


TAKERS = (take_loop, take_next, take_some, list,
          lambda x: list(tuple(x)), lambda x: [v for v in x],
          lambda x: list(collections.deque(x)))


class TestAgainstGenerators(unittest.TestCase):

    def check(self, seed, depth):
        rnd = random.Random(seed)
        native, model = build(rnd, depth)
        want = list(model)
        taker = rnd.choice(TAKERS)
        got = taker(native)
        self.assertEqual(got, want, (seed, depth))
        # An iterator that has ended stays ended.
        self.assertEqual(list(native), [], (seed, depth))

    def test_two_deep(self):
        for seed in range(3000):
            self.check(seed, 2)

    def test_three_deep(self):
        for seed in range(3000):
            self.check(seed, 3)

    def test_five_deep(self):
        for seed in range(400):
            self.check(seed, 5)

    def test_what_is_left_of_a_shared_source(self):
        # How many items an adapter takes from a source that others see.
        def natives(a, b, k):
            return (
                zip(it.chain(a), it.chain(b)),
                it.compress(it.chain(a), it.chain(b)),
                it.zip_longest(it.chain(a), it.chain(b), fillvalue="-"),
                it.islice(it.chain(a, b), k),
                it.pairwise(it.chain(a, b)),
                it.takewhile(not_last, it.chain(a, b)),
                enumerate(it.chain(a, b), 5),
                zip(it.chain(b), it.chain(a), it.chain(b)),
            )[self.kind]

        def models(a, b, k):
            return (
                g_zip(a, b),
                g_compress(a, b),
                g_longest(a, b),
                g_islice(g_chain(a, b), 0, k, 1),
                g_pairwise(g_chain(a, b)),
                g_takewhile(not_last, g_chain(a, b)),
                g_enumerate(g_chain(a, b), 5),
                g_zip(b, a, b),
            )[self.kind]

        for self.kind in range(8):
            for na in range(5):
                for nb in range(5):
                    for k in range(1, 5):
                        rows = []
                        for make in natives, models:
                            a = iter([1, 7, 3, 4, 5][:na])
                            b = iter([1, 0, 1, 1, 1][:nb])
                            x = make(a, b, k)
                            first = []
                            rest = None
                            for v in x:
                                first.append(v)
                                if len(first) == k:
                                    rest = take_loop(x)
                                    break
                            rows.append((first, rest, list(a), list(b)))
                        self.assertEqual(rows[0], rows[1],
                                         (self.kind, na, nb, k))

    def test_unpacking_loops(self):
        xs = [1, 2, 3]
        for _ in range(300):
            self.assertEqual(take_pairs(zip(it.chain(xs, xs), it.chain(xs))),
                             [(1, 1), (2, 2), (3, 3)])
            self.assertEqual(take_pairs(enumerate(it.chain([], xs, ()))),
                             [(0, 1), (1, 2), (2, 3)])
            self.assertEqual(
                take_pairs(it.chain(enumerate(xs), zip(xs, "ab"))),
                [(0, 1), (1, 2), (2, 3), (1, "a"), (2, "b")])


class TestEnds(unittest.TestCase):

    def test_tee_of_a_chain(self):
        xs = [1, 2, 3]
        for _ in range(200):
            a, b, c = it.tee(it.chain(xs, iter(xs)), 3)
            self.assertEqual(next(a), 1)
            self.assertEqual(take_loop(b), xs + xs)
            self.assertEqual(take_loop(a), [2, 3] + xs)
            self.assertEqual(list(c), xs + xs)
            self.assertEqual(list(a) + list(b) + list(c), [])

    def test_cycle_of_a_chain(self):
        c = it.cycle(it.chain([1], it.chain("a", ())))
        self.assertEqual([next(c) for _ in range(5)], [1, "a", 1, "a", 1])
        self.assertEqual(list(it.cycle(it.chain((), []))), [])

    def test_strict_zips(self):
        def pairs(a, b):
            out = []
            try:
                for p in zip(it.chain(a), it.chain(b), strict=True):
                    out.append(p)
            except ValueError as e:
                out.append(str(e))
            return out
        for _ in range(100):
            self.assertEqual(pairs("ab", [1, 2]), [("a", 1), ("b", 2)])
            self.assertEqual(
                pairs("ab", [1]),
                [("a", 1), "zip() argument 2 is shorter than argument 1"])
            self.assertEqual(
                pairs("a", [1, 2]),
                [("a", 1), "zip() argument 2 is longer than argument 1"])

    def test_a_source_that_is_not_iterable(self):
        for _ in range(100):
            c = it.chain(iter([1]), 5, [2])
            out = []
            with self.assertRaises(TypeError):
                for x in c:
                    out.append(x)
            self.assertEqual(out, [1])
            self.assertEqual(list(c), [])
            c = it.chain.from_iterable({1: [1], 2: 5}.values())
            with self.assertRaises(TypeError):
                list(c)

    def test_a_dict_that_changes(self):
        def run():
            d = {1: 1, 2: 2}
            out = []
            try:
                for x in it.chain(it.chain(d), [3]):
                    out.append(x)
                    d[x + 10] = x
            except RuntimeError as e:
                out.append(str(e))
            return out
        for _ in range(100):
            self.assertEqual(run(), [1, "dictionary changed size during iteration"])

    def test_an_error_partway(self):
        def bad():
            yield 1
            raise KeyError("x")
        for _ in range(100):
            for make, want in (
                (lambda: zip(it.chain("ab"), it.chain(bad())), [("a", 1)]),
                (lambda: it.zip_longest(it.chain("ab"), it.chain(bad())),
                 [("a", 1)]),
                (lambda: it.compress(it.chain("ab"), it.chain(bad())), ["a"]),
                (lambda: it.chain(it.chain("a"), it.chain(bad())), ["a", 1]),
            ):
                out = []
                with self.assertRaises(KeyError):
                    for x in make():
                        out.append(x)
                self.assertEqual(out, want)

    def test_truths_that_run_code(self):
        class T:
            asked = 0

            def __init__(self, v):
                self.v = v

            def __bool__(self):
                T.asked += 1
                return self.v

        ts = [T(True), T(False), T(True)]
        for n in range(1, 60):
            self.assertEqual(list(filter(None, it.chain(ts))), [ts[0], ts[2]])
            self.assertEqual(take_loop(it.filterfalse(None, it.chain(ts))),
                             [ts[1]])
            self.assertEqual(
                take_loop(it.compress(it.chain("abc"), it.chain(ts))),
                ["a", "c"])
            self.assertEqual(T.asked, 9 * n)

    def test_keys_that_raise(self):
        for _ in range(100):
            g = it.groupby(it.chain([2, 1], [0, 4]), lambda x: 4 // x)
            out = []
            with self.assertRaises(ZeroDivisionError):
                for k, v in g:
                    out.append((k, list(v)))
            self.assertEqual(out, [(2, [2])])


class TestReleases(unittest.TestCase):

    def test_sources_let_go(self):
        class Item:
            pass

        def refs(n):
            items = [Item() for _ in range(n)]
            return items, [weakref.ref(x) for x in items]

        for make in (
            lambda a, b: it.chain(it.chain(a), iter(b)),
            lambda a, b: zip(it.chain(a), it.chain(b)),
            lambda a, b: it.zip_longest(it.chain(a), it.chain(b)),
            lambda a, b: it.tee(it.chain(a, b))[0],
            lambda a, b: it.pairwise(it.chain(a, b)),
            lambda a, b: it.compress(it.chain(a), it.chain(b)),
            lambda a, b: enumerate(it.chain(iter(a), b)),
            lambda a, b: it.islice(it.chain(it.chain(a), b), 5),
        ):
            for _ in range(60):
                a, ra = refs(3)
                b, rb = refs(3)
                x = make(a, b)
                del a, b
                n = 0
                for v in x:
                    n += 1
                self.assertGreater(n, 2)
                del x, v
                gc.collect(0)
                self.assertEqual([r() for r in ra + rb], [None] * 6)

    def test_finalizers_run(self):
        log = []

        class Item:
            def __init__(self, n):
                self.n = n

            def __del__(self):
                log.append(self.n)

        for _ in range(60):
            del log[:]
            for v in it.chain(it.chain([Item(1), Item(2)]), [Item(3)]):
                pass
            del v
            self.assertEqual(sorted(log), [1, 2, 3])


if __name__ == "__main__":
    unittest.main()
