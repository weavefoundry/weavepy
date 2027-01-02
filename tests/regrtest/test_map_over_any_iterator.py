"""Loops over ``map``: each kind of source, callbacks of each kind, and what
a callback may do to the loop."""

import collections
import gc
import itertools
import unittest


class Counter:
    def __init__(self):
        self.calls = 0

    def step(self, x):
        self.calls += 1
        return self.keep(x)

    def keep(self, x):
        return x

    def __call__(self, x):
        self.calls += 1
        return self.keep(x)


COUNT = Counter()


def runs(x):
    COUNT.calls += 1
    return COUNT.keep(x)


def pure(x):
    return x


def fails(x):
    COUNT.calls += 1
    if COUNT.keep(x) in (7, (7, 7)):
        raise ValueError(x)
    return x


def stops(x):
    COUNT.calls += 1
    if COUNT.keep(x) == 7:
        raise StopIteration
    return x


def loop(f, it):
    out = []
    for x in map(f, it):
        out.append(x)
    return out


class Gone:
    """Notes when it's freed."""

    def __init__(self, log, i):
        self.log = log
        self.i = i

    def __del__(self):
        self.log.append(self.i)


def sources(n):
    xs = list(range(n))
    d = dict.fromkeys(xs)
    ragged = "a\u00e9\u4e2d\U0001f600" * (n // 4)
    return {
        "range": lambda: range(n),
        "backwards": lambda: range(n, 0, -3),
        "empty": lambda: range(5, 5),
        "list": lambda: xs,
        "tuple": lambda: tuple(xs),
        "reversed": lambda: reversed(xs),
        "keys": lambda: d,
        "values": lambda: d.values(),
        "items": lambda: d.items(),
        "backwards keys": lambda: reversed(d),
        "set": lambda: set(xs),
        "frozenset": lambda: frozenset(xs),
        "str": lambda: "abcd" * (n // 4),
        "wide str": lambda: ragged,
        "bytes": lambda: b"abcd" * (n // 4),
        "bytearray": lambda: bytearray(b"abcd" * (n // 4)),
        "enumerate": lambda: enumerate(xs, 5),
        "enumerate str": lambda: enumerate(ragged),
        "zip": lambda: zip(xs, xs),
        "chain": lambda: itertools.chain(xs, "ab", xs),
        "islice": lambda: itertools.islice(xs, 2, None, 3),
        "filter": lambda: filter(None, xs),
        "map": lambda: map(str, xs),
        "map that runs": lambda: map(runs, xs),
        "generator": lambda: (x for x in xs),
        "deque": lambda: collections.deque(xs),
    }


class SourceTests(unittest.TestCase):
    def test_items(self):
        for name, make in sources(400).items():
            expected = list(make())
            for f in runs, pure, COUNT.step, COUNT.keep, COUNT:
                with self.subTest(source=name, function=f):
                    for _ in range(3):
                        self.assertEqual(loop(f, make()), expected)
            with self.subTest(source=name, function="type"):
                self.assertEqual(loop(type, make()),
                                 [type(x) for x in expected])
                self.assertEqual(loop(repr, make()),
                                 [repr(x) for x in expected])

    def test_each_item_once(self):
        for name, make in sources(400).items():
            if name == "map that runs":
                continue
            with self.subTest(source=name):
                n = len(list(make()))
                COUNT.calls = 0
                loop(runs, make())
                self.assertEqual(COUNT.calls, n)

    def test_errors(self):
        for name in "range", "list", "keys", "set", "enumerate", "zip":
            with self.subTest(source=name):
                it = iter(sources(20)[name]())
                if name == "enumerate":
                    it = ((x, x) for x, _ in enumerate(range(20)))
                got = []
                for _ in range(30):
                    try:
                        for x in map(fails, it):
                            got.append(x)
                        break
                    except ValueError as e:
                        self.assertIn(e.args[0], (7, (7, 7)))
                self.assertEqual(len(got), 19)

    def test_a_stop(self):
        # The loop ends, and the source goes on from there.
        for name in "range", "list", "keys", "reversed":
            with self.subTest(source=name):
                everything = list(sources(20)[name]())
                it = iter(sources(20)[name]())
                got = loop(stops, it)
                at = everything.index(7)
                self.assertEqual(got, everything[:at])
                self.assertEqual(list(it), everything[at + 1:])

    def test_pure_calls_that_fail(self):
        for _ in range(5):
            with self.assertRaises(TypeError):
                loop(len, range(10))
            with self.assertRaises(TypeError):
                loop(ord, enumerate("abc"))
            it = iter(["a", "b", "cc", "d"])
            with self.assertRaises(TypeError):
                loop(ord, it)
            self.assertEqual(list(it), ["d"])
            it = enumerate(["1", "2"])
            with self.assertRaises(TypeError):
                loop(int, it)
            self.assertEqual(list(it), [(1, "2")])

    def test_strange_ranges(self):
        big = 2**63
        for r in (range(big - 3, big + 3), range(-big, -big + 3),
                  range(big - 2, big - 1), range(0, big, big // 2)):
            for f in pure, runs, str:
                self.assertEqual(loop(f, r), [f(x) for x in r])


class ChangeTests(unittest.TestCase):
    def test_a_callback_that_steps_the_source(self):
        for make in (lambda: iter(range(100)), lambda: iter(list(range(100))),
                     lambda: enumerate(range(100)),
                     lambda: iter(dict.fromkeys(range(100)))):
            it = make()

            def skip(x):
                COUNT.calls += 1
                next(it, None)
                return x

            self.assertEqual(loop(skip, it), list(make())[::2])

    def test_a_callback_that_steps_the_map(self):
        inner = []

        def skip(x):
            COUNT.calls += 1
            if x % 10 == 3:
                inner.append(next(m))
            return x

        m = map(skip, range(100))
        got = [x for x in m]
        self.assertEqual(sorted(got + inner), list(range(100)))
        self.assertEqual(inner, [x + 1 for x in range(3, 100, 10)])

    def test_a_dictionary_that_changes(self):
        def add(x):
            if x == 50:
                d[1000] = 1
            return COUNT.keep(x)

        for view in dict.keys, dict.values, dict.items:
            d = dict.fromkeys(range(100))
            if view is dict.values:
                d = {i: i for i in range(100)}
            f = (lambda x: add(x[0])) if view is dict.items else add
            with self.assertRaisesRegex(RuntimeError, "changed size"):
                loop(f, view(d))

    def test_a_list_that_changes(self):
        xs = list(range(50))

        def cut(x):
            if x == 20:
                del xs[30:]
            return COUNT.keep(x)

        self.assertEqual(loop(cut, xs), list(range(30)))

        def grow(x):
            if x < 50:
                ys.append(x + 100)
            return COUNT.keep(x)

        ys = list(range(50))
        self.assertEqual(len(loop(grow, ys)), 100)

    def test_another_function_in_place(self):
        names = {"COUNT": COUNT}
        exec("def f(x):\n"
             "    COUNT.calls += 1\n"
             "    if x == 60:\n"
             "        f.__code__ = g.__code__\n"
             "    return COUNT.keep(x)\n"
             "def g(x):\n"
             "    return -x\n", names)
        got = loop(names["f"], range(100))
        self.assertEqual(got, list(range(61)) + [-x for x in range(61, 100)])

    def test_a_generator_function(self):
        def gen(x):
            yield x
            yield runs(x)

        got = [list(g) for g in loop(gen, range(300))]
        self.assertEqual(got, [[x, x] for x in range(300)])


class LifeTests(unittest.TestCase):
    def test_items_are_freed(self):
        for wrap in iter, enumerate, itertools.chain, reversed:
            log = []
            f = COUNT.step
            m = map(f, wrap([Gone(log, i) for i in range(40)]))
            seen = 0
            for x in m:
                seen += 1
                del x
            del m
            gc.collect()
            self.assertEqual((seen, sorted(log)), (40, list(range(40))))

    def test_a_loop_left_early(self):
        for wrap in iter, enumerate, itertools.chain:
            log = []
            source = wrap([Gone(log, i) for i in range(40)])
            for i, x in enumerate(map(runs, source)):
                if i == 10:
                    break
            self.assertEqual(len(list(source)), 29)
            del x, source
            gc.collect()
            self.assertEqual(sorted(log), list(range(40)))


if __name__ == "__main__":
    unittest.main()
