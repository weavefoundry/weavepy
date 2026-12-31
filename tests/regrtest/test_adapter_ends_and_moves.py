"""Loops over `chain`, `map`, `zip`, `islice` and the other adapters whose
sources are generators and Python iterators: every item, every end, the order
of what runs, and what an early exit leaves."""

import functools
import itertools
import operator
import unittest

N = 200


def count(n, log=None):
    try:
        for i in range(n):
            yield i
    finally:
        if log is not None:
            log.append(("end", n))


def plain(n):
    for i in range(n):
        yield i


def fails(n):
    for i in range(n):
        yield i
    raise KeyError(n)


def leaks(n):
    for i in range(n):
        yield i
    return "value"


class Steps:
    def __init__(self, n):
        self.n = n

    def __iter__(self):
        return self

    def __next__(self):
        self.n -= 1
        if self.n < 0:
            raise StopIteration
        return self.n


class Logs(Steps):
    def __init__(self, n, log):
        self.n = n
        self.log = log

    def __next__(self):
        self.log.append(self.n)
        self.n -= 1
        if self.n < 0:
            raise StopIteration
        return self.n


ADAPTERS = {
    "chain": lambda g: itertools.chain(g(3), g(2)),
    "chain empty": lambda g: itertools.chain(g(0), g(0), g(2), g(0)),
    "chain none": lambda g: itertools.chain(g(0)),
    "chain mixed": lambda g: itertools.chain([9], g(2), (8, 7), g(1), "ab", g(0)),
    "chain ranges": lambda g: itertools.chain(range(2), g(2), range(1)),
    "chain lazily": lambda g: itertools.chain.from_iterable(g(k) for k in (2, 0, 1)),
    "chain list": lambda g: itertools.chain.from_iterable([g(2), g(3)]),
    "chain nested": lambda g: itertools.chain(itertools.chain(g(1), g(2)), g(1)),
    "chain of adapters": lambda g: itertools.chain(map(str, g(2)), enumerate(g(2)), zip(g(1))),
    "map": lambda g: map(lambda x: x + 1, g(3)),
    "map str": lambda g: map(str, g(3)),
    "map two": lambda g: map(operator.add, g(3), g(2)),
    "filter": lambda g: filter(lambda x: x % 2, g(4)),
    "filter none": lambda g: filter(None, g(4)),
    "filterfalse": lambda g: itertools.filterfalse(lambda x: x % 2, g(4)),
    "zip": lambda g: zip(g(3), g(2)),
    "zip one": lambda g: zip(g(2)),
    "zip three": lambda g: zip(g(3), g(3), g(2)),
    "zip list": lambda g: zip([5, 6], g(3)),
    "zip longest": lambda g: itertools.zip_longest(g(3), g(1)),
    "enumerate": lambda g: enumerate(g(3)),
    "enumerate start": lambda g: enumerate(g(3), 5),
    "islice": lambda g: itertools.islice(g(5), 3),
    "islice short": lambda g: itertools.islice(g(2), 9),
    "islice step": lambda g: itertools.islice(g(9), 1, None, 3),
    "takewhile": lambda g: itertools.takewhile(lambda x: x < 2, g(5)),
    "takewhile all": lambda g: itertools.takewhile(lambda x: x < 9, g(3)),
    "dropwhile": lambda g: itertools.dropwhile(lambda x: x < 2, g(5)),
    "accumulate": lambda g: itertools.accumulate(g(4)),
    "accumulate from": lambda g: itertools.accumulate(g(4), operator.mul, initial=1),
    "accumulate empty": lambda g: itertools.accumulate(g(0)),
    "pairwise": lambda g: itertools.pairwise(g(4)),
    "pairwise one": lambda g: itertools.pairwise(g(1)),
    "starmap": lambda g: itertools.starmap(operator.add, zip(g(3), g(3))),
    "compress": lambda g: itertools.compress(g(4), g(4)),
    "batched": lambda g: itertools.batched(g(5), 2),
    "map of map": lambda g: map(str, map(abs, g(3))),
    "enumerate zip": lambda g: enumerate(zip(g(2), g(2))),
    "islice chain": lambda g: itertools.islice(itertools.chain(g(2), g(3)), 4),
    "groupby": lambda g: ((k, list(v)) for k, v in itertools.groupby(g(5), lambda x: x // 2)),
}

# The ones that end with their source's own StopIteration, value and all.
PASS_ON = {
    "accumulate",
    "accumulate empty",
    "accumulate from",
    "compress",
    "dropwhile",
    "enumerate",
    "enumerate start",
    "enumerate zip",
    "filter",
    "filter none",
    "filterfalse",
    "islice short",
    "islice step",
    "map",
    "map of map",
    "map str",
    "map two",
    "pairwise",
    "pairwise one",
    "starmap",
    "takewhile all",
    "zip",
    "zip one",
    "zip three",
}

SOURCES = {"plain": plain, "count": count, "leaks": leaks, "steps": Steps}


def loop(it):
    out = []
    for x in it:
        out.append(x)
    return out


def unpack(it):
    out = []
    for a, b in it:
        out.append((a, b))
    return out


def first(it):
    for x in it:
        return x
    return "none"


def by_next(it):
    out = []
    while True:
        try:
            out.append(next(it))
        except StopIteration as e:
            return out, e.value


class ItemTests(unittest.TestCase):
    def test_every_adapter(self):
        for name, make in ADAPTERS.items():
            for kind, source in SOURCES.items():
                want = list(make(source))
                end = "value" if kind == "leaks" and name in PASS_ON else None
                with self.subTest(adapter=name, source=kind):
                    for _ in range(N):
                        got = loop(make(source))
                        if got != want:
                            self.assertEqual(got, want)
                    for _ in range(40):
                        # (An adapter passes on its source's StopIteration.)
                        self.assertEqual(by_next(make(source)), (want, end))
                        self.assertEqual(first(make(source)), want[0] if want else "none")
                        self.assertEqual([x for x in make(source)], want)

    def test_one_loop_sees_them_all(self):
        wants = {
            (name, kind): list(make(source))
            for name, make in ADAPTERS.items()
            for kind, source in SOURCES.items()
        }
        for _ in range(12):
            for (name, kind), want in wants.items():
                self.assertEqual(loop(ADAPTERS[name](SOURCES[kind])), want, (name, kind))

    def test_unpacked(self):
        for name in ("zip", "zip list", "enumerate", "pairwise", "zip longest"):
            for source in SOURCES.values():
                want = list(ADAPTERS[name](source))
                for _ in range(N):
                    self.assertEqual(unpack(ADAPTERS[name](source)), want)


class EndTests(unittest.TestCase):
    def test_ended_stays_ended(self):
        for name, make in ADAPTERS.items():
            for source in (plain, Steps):
                for _ in range(20):
                    it = make(source)
                    loop(it)
                    self.assertEqual(loop(it), [], name)
                    self.assertEqual(next(it, "over"), "over", name)

    def test_held_adapter_goes_on(self):
        def take(it, n):
            out = []
            for x in it:
                out.append(x)
                if len(out) == n:
                    break
            return out

        for _ in range(N):
            it = itertools.chain(plain(3), plain(2))
            self.assertEqual(take(it, 2), [0, 1])
            self.assertEqual(take(it, 2), [2, 0])
            self.assertEqual(take(it, 9), [1])
            self.assertEqual(take(it, 9), [])

    def test_finally_order(self):
        def run(log):
            for x in itertools.chain(count(1, log), count(2, log), [5], count(0, log)):
                log.append(x)
            log.append("after")

        for _ in range(N):
            log = []
            run(log)
            self.assertEqual(
                log,
                [0, ("end", 1), 0, 1, ("end", 2), 5, ("end", 0), "after"],
            )

    def test_early_exit_closes(self):
        def run(make, log):
            for x in make(log):
                log.append(x)
                break
            log.append("after")

        makers = [
            lambda log: itertools.chain(count(3, log), count(2, log)),
            lambda log: map(abs, count(3, log)),
            lambda log: enumerate(count(3, log)),
            lambda log: itertools.islice(count(3, log), 2),
        ]
        firsts = [0, 0, (0, 0), 0]
        for make, item in zip(makers, firsts):
            for _ in range(N):
                log = []
                run(make, log)
                self.assertEqual(log, [item, ("end", 3), "after"])

    def test_sources_are_made_when_reached(self):
        def sources(log):
            for n in (1, 0, 2):
                log.append(("make", n))
                yield count(n, log)

        def run(log):
            for x in itertools.chain.from_iterable(sources(log)):
                log.append(x)

        for _ in range(N):
            log = []
            run(log)
            self.assertEqual(
                log,
                [
                    ("make", 1),
                    0,
                    ("end", 1),
                    ("make", 0),
                    ("end", 0),
                    ("make", 2),
                    0,
                    1,
                    ("end", 2),
                ],
            )

    def test_side_effects_of_next_run_once(self):
        for name, make in ADAPTERS.items():
            log = []
            loop(make(lambda n: Logs(n, log)))
            want = list(log)
            for _ in range(60):
                log.clear()
                loop(make(lambda n: Logs(n, log)))
                self.assertEqual(log, want, name)

    def test_finished_generators_are_let_go(self):
        import weakref

        def sources(refs):
            for n in (2, 1):
                g = plain(n)
                refs.append(weakref.ref(g))
                yield g
                del g

        def run():
            refs = []
            alive = []
            for x in itertools.chain.from_iterable(sources(refs)):
                alive.append((x, [r() is not None for r in refs]))
            return alive, [r() for r in refs]

        # (The sources' own `g` holds the first until it goes on.)
        for _ in range(N):
            alive, after = run()
            self.assertEqual(alive, [(0, [True]), (1, [True]), (0, [False, True])])
            self.assertEqual(after, [None, None])

        def held():
            gens = [plain(2), plain(1)]
            refs = [weakref.ref(g) for g in gens]
            it = itertools.chain(*gens)
            gens.clear()
            alive = [refs[0]() is not None for x in it]
            return alive, [r() for r in refs]

        # (The arguments' tuple holds all of them until the end.)
        for _ in range(N):
            self.assertEqual(held(), ([True] * 3, [None, None]))

    def test_active_kept_by_its_owner(self):
        for _ in range(N):
            g = plain(3)
            next(g)
            self.assertEqual(loop(itertools.chain(g, [9])), [1, 2, 9])
            self.assertEqual(loop(itertools.chain(g, g, plain(1))), [0])

    def test_same_generator_twice(self):
        for _ in range(N):
            g = plain(5)
            self.assertEqual(loop(zip(g, g)), [(0, 1), (2, 3)])
            g = plain(4)
            self.assertEqual(loop(itertools.chain(itertools.islice(g, 2), [9], g)), [0, 1, 9, 2, 3])


class ErrorTests(unittest.TestCase):
    def test_source_raises(self):
        def run(it):
            out = []
            try:
                for x in it:
                    out.append(x)
            except KeyError as e:
                return out, e.args
            return out, None

        cases = [
            (lambda: itertools.chain(plain(1), fails(2), plain(1)), [0, 0, 1]),
            (lambda: map(abs, fails(2)), [0, 1]),
            (lambda: enumerate(fails(2)), [(0, 0), (1, 1)]),
            (lambda: zip(plain(5), fails(2)), [(0, 0), (1, 1)]),
            (lambda: itertools.islice(fails(2), 9), [0, 1]),
            (lambda: filter(None, fails(2)), [1]),
            (lambda: itertools.accumulate(fails(2)), [0, 1]),
            (lambda: itertools.pairwise(fails(2)), [(0, 1)]),
        ]
        for make, want in cases:
            for _ in range(N):
                self.assertEqual(run(make()), (want, (2,)))
        for _ in range(N):
            self.assertEqual(run(itertools.islice(fails(2), 2)), ([0, 1], None))

    def test_chain_goes_on_after_an_error(self):
        for _ in range(N):
            it = itertools.chain(fails(1), [7])
            self.assertEqual(next(it), 0)
            with self.assertRaises(KeyError):
                next(it)
            self.assertEqual(loop(it), [7])

    def test_not_iterable(self):
        for _ in range(N):
            out = []
            with self.assertRaises(TypeError):
                for x in itertools.chain(plain(2), 5, plain(1)):
                    out.append(x)
            self.assertEqual(out, [0, 1])

    def test_callback_raises(self):
        def bad(x):
            if x == 2:
                raise ValueError(x)
            return x

        for _ in range(N):
            out = []
            with self.assertRaises(ValueError):
                for x in map(bad, plain(5)):
                    out.append(x)
            self.assertEqual(out, [0, 1])

    def test_callback_stops(self):
        def stop(x):
            if x == 2:
                raise StopIteration
            return x

        for _ in range(N):
            self.assertEqual(loop(map(stop, plain(5))), [0, 1])
            self.assertEqual(loop(itertools.chain(map(stop, plain(5)), [8])), [0, 1, 8])


class RecursiveTests(unittest.TestCase):
    def test_trees(self):
        def walk(tree):
            yield tree[0]
            for x in itertools.chain.from_iterable(map(walk, tree[1:])):
                yield x

        def numbered(tree):
            for i, sub in enumerate(tree[1:]):
                yield from numbered(sub)
                yield i, sub[0]

        tree = (1, (2, (3,), (4, (5,))), (6,), (7, (8,), (9,)))
        for _ in range(N):
            self.assertEqual(list(walk(tree)), [1, 2, 3, 4, 5, 6, 7, 8, 9])
            self.assertEqual(
                list(numbered(tree)),
                [(0, 3), (0, 5), (1, 4), (0, 2), (1, 6), (0, 8), (1, 9), (2, 7)],
            )

    def test_itself(self):
        for _ in range(60):

            def again():
                yield 1
                yield from it

            it = itertools.chain(again(), [2])
            with self.assertRaises(ValueError):
                loop(it)

    def test_reduce_with_generators(self):
        for _ in range(N):
            total = functools.reduce(operator.add, itertools.chain(plain(3), plain(4)), 1)
            self.assertEqual(total, 10)


if __name__ == "__main__":
    unittest.main()
