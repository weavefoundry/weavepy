"""The itertools, zip, and enumerate over a map or a filter of a Python
function, drained by built-ins: what they give, in what order they ask their
sources, and where they leave them."""

import array
import collections
import gc
import itertools
import sys
import unittest
import weakref

log = []
# What the callbacks do on the way, if anything.
HOOK = None


def work(x):
    for _ in (1,):
        pass
    if HOOK:
        HOOK()
    log.append(x)
    return x + 1


def small(x):
    for _ in (1,):
        pass
    if HOOK:
        HOOK()
    log.append(x)
    return x < 15


def twice(x):
    return [small(x), x]


def plus(a, b):
    for _ in (1,):
        pass
    if HOOK:
        HOOK()
    log.append((a, b))
    return a + b


def three(a, b, c):
    for _ in (1,):
        pass
    return (a, b, c)


class Noisy:
    """An iterator that logs what it gives."""

    def __init__(self, name, items):
        self.name = name
        self.it = iter(items)

    def __iter__(self):
        return self

    def __next__(self):
        v = next(self.it)
        log.append((self.name, v))
        return v


# The same adapters in Python.
def p_map(f, *its):
    its = [iter(i) for i in its]
    while True:
        row = []
        for i in its:
            try:
                row.append(next(i))
            except StopIteration:
                return
        yield f(*row)


def p_filter(f, it, want=True):
    for x in it:
        if bool(f(x)) == want:
            yield x


def p_zip(*its):
    return p_map(lambda *row: row, *its)


def p_enumerate(it, n=0):
    for x in it:
        yield (n, x)
        n += 1


def p_islice(it, stop):
    it = iter(it)
    for _ in range(stop):
        try:
            yield next(it)
        except StopIteration:
            return


def p_chain(*its):
    for it in its:
        yield from it


def p_takewhile(f, it):
    for x in it:
        if not f(x):
            return
        yield x


def p_dropwhile(f, it):
    it = iter(it)
    for x in it:
        if not f(x):
            yield x
            break
    yield from it


def p_starmap(f, it):
    for row in it:
        yield f(*row)


def p_accumulate(it, f, *, initial=None):
    it = iter(it)
    total = initial
    if total is None:
        for total in it:
            break
        else:
            return
    yield total
    for x in it:
        total = f(total, x)
        yield total


class Native:
    map = map
    filter = filter
    filterfalse = itertools.filterfalse
    zip = zip
    enumerate = enumerate
    islice = itertools.islice
    chain = itertools.chain
    takewhile = itertools.takewhile
    dropwhile = itertools.dropwhile
    starmap = itertools.starmap
    accumulate = itertools.accumulate


class Python:
    map = staticmethod(p_map)
    filter = staticmethod(p_filter)
    filterfalse = staticmethod(lambda f, it: p_filter(f, it, False))
    zip = staticmethod(p_zip)
    enumerate = staticmethod(p_enumerate)
    islice = staticmethod(p_islice)
    chain = staticmethod(p_chain)
    takewhile = staticmethod(p_takewhile)
    dropwhile = staticmethod(p_dropwhile)
    starmap = staticmethod(p_starmap)
    accumulate = staticmethod(p_accumulate)


XS = list(range(20))
def each(xs):
    for x in xs:
        yield x


def calls(xs, add=True):
    for x in xs:
        yield work(x) if add else x
        small(0)
    log.append("source ends")


SHAPES = {
    "map": lambda m, xs, ys: m.map(work, xs),
    "map of two": lambda m, xs, ys: m.map(plus, xs, ys),
    "map of three": lambda m, xs, ys: m.map(three, xs, ys, range(5, 30)),
    "map of two over one": lambda m, xs, ys: (lambda i: m.map(plus, i, i))(
        iter(xs)
    ),
    "map of a map": lambda m, xs, ys: m.map(work, m.map(work, xs)),
    "filter": lambda m, xs, ys: m.filter(small, xs),
    "filterfalse": lambda m, xs, ys: m.filterfalse(small, xs),
    "filter of a map": lambda m, xs, ys: m.filter(small, m.map(work, xs)),
    "enumerate": lambda m, xs, ys: m.enumerate(m.map(work, xs), 7),
    "enumerate of a filter": lambda m, xs, ys: m.enumerate(
        m.filter(small, xs)
    ),
    "zip": lambda m, xs, ys: m.zip(ys, m.map(work, xs)),
    "zip, calls first": lambda m, xs, ys: m.zip(m.map(work, xs), ys),
    "zip of three": lambda m, xs, ys: m.zip(xs, ys, m.map(work, xs)),
    "zip of two maps": lambda m, xs, ys: m.zip(
        m.map(work, xs), m.map(small, ys)
    ),
    "zip over one": lambda m, xs, ys: (lambda i: m.zip(i, m.map(work, i)))(
        iter(xs)
    ),
    "islice": lambda m, xs, ys: m.islice(m.map(work, xs), 9),
    "islice past the end": lambda m, xs, ys: m.islice(m.map(work, xs), 99),
    "chain": lambda m, xs, ys: m.chain(
        m.map(work, xs), (), m.filter(small, ys), xs
    ),
    "takewhile": lambda m, xs, ys: m.takewhile(small, xs),
    "takewhile over enumerate": lambda m, xs, ys: m.takewhile(
        lambda p: small(p[1]), m.enumerate(xs)
    ),
    "dropwhile": lambda m, xs, ys: m.dropwhile(small, xs),
    "starmap": lambda m, xs, ys: m.starmap(plus, m.zip(xs, ys)),
    "starmap of lists": lambda m, xs, ys: m.starmap(
        plus, [[x, x] for x in xs]
    ),
    "starmap of one": lambda m, xs, ys: m.starmap(work, [(x,) for x in xs]),
    "accumulate": lambda m, xs, ys: m.accumulate(xs, plus),
    "accumulate with a start": lambda m, xs, ys: m.accumulate(
        xs, plus, initial=5
    ),
    "enumerate of a zip": lambda m, xs, ys: m.enumerate(
        m.zip(ys, m.map(work, xs))
    ),
    "islice of an enumerate": lambda m, xs, ys: m.islice(
        m.enumerate(m.map(work, xs)), 4
    ),
    "zip of an islice": lambda m, xs, ys: m.zip(
        ys, m.islice(m.map(work, xs), 6)
    ),
    "chain of a takewhile": lambda m, xs, ys: m.chain(
        m.takewhile(small, xs), m.map(work, ys)
    ),
    "filter over a map": lambda m, xs, ys: m.filter(small, m.map(work, xs)),
    "takewhile over a map": lambda m, xs, ys: m.takewhile(
        small, m.map(work, xs)
    ),
    "starmap over a map": lambda m, xs, ys: m.starmap(
        plus, m.map(twice, xs)
    ),
    "accumulate over a map": lambda m, xs, ys: m.accumulate(
        m.map(work, xs), plus
    ),
    "three maps": lambda m, xs, ys: m.map(
        work, m.map(small, m.map(work, xs))
    ),
    "maps over calls": lambda m, xs, ys: m.map(
        small, m.map(work, calls(xs))
    ),
    "map over a filter": lambda m, xs, ys: m.map(
        work, m.filter(small, xs)
    ),
    "map over a generator": lambda m, xs, ys: m.map(work, each(xs)),
    "map over calls": lambda m, xs, ys: m.map(work, calls(xs)),
    "filter over a generator": lambda m, xs, ys: m.filter(small, each(xs)),
    "filter over calls": lambda m, xs, ys: m.filter(small, calls(xs)),
    "filterfalse over calls": lambda m, xs, ys: m.filterfalse(
        small, calls(xs)
    ),
    "takewhile over calls": lambda m, xs, ys: m.takewhile(small, calls(xs)),
    "dropwhile over a generator": lambda m, xs, ys: m.dropwhile(
        small, each(xs)
    ),
    "dropwhile over calls": lambda m, xs, ys: m.dropwhile(small, calls(xs)),
    "starmap over calls": lambda m, xs, ys: m.starmap(
        plus, calls([(x, x) for x in xs], False)
    ),
    "accumulate over calls": lambda m, xs, ys: m.accumulate(calls(xs), plus),
    "enumerate of a map over calls": lambda m, xs, ys: m.enumerate(
        m.map(work, calls(xs))
    ),
    "zip with a map over a generator": lambda m, xs, ys: m.zip(
        ys, m.map(work, each(xs))
    ),
}


def into_deque(it):
    d = collections.deque()
    d.extend(it)
    return list(d)


def into_list(it):
    out = ["first"]
    out.extend(it)
    return out


TAKERS = {
    "list": list,
    "tuple": tuple,
    "extend": into_list,
    "deque": into_deque,
    "star": lambda it: [*it],
    "loop": lambda it: [v for v in it],
    "in": lambda it: "nothing" in it,
    "any": lambda it: any(v == 6 for v in it),
    "sorted": lambda it: sorted(it, key=repr),
}


def both(make, take):
    """What `take` gives of both kinds of adapters, and the log."""
    seen = []
    for m in (Native, Python):
        del log[:]
        seen.append((take(make(m)), log[:]))
    return seen


class Same(unittest.TestCase):
    def check(self, make, take, name):
        ours, theirs = both(make, take)
        self.assertEqual(ours, theirs, name)

    def test_every_shape_and_taker(self):
        for _ in range(12):
            for shape, make in SHAPES.items():
                for taker, take in TAKERS.items():
                    self.check(
                        lambda m: make(m, XS, XS[::-1]), take, (shape, taker)
                    )

    def test_sources_of_other_lengths(self):
        pairs = [([], XS), (XS, []), (XS, XS[:5]), (XS[:5], XS), ([1], [2])]
        for _ in range(12):
            for shape, make in SHAPES.items():
                for xs, ys in pairs:
                    self.check(
                        lambda m: make(m, xs, ys), list, (shape, len(xs))
                    )

    def test_sources_that_run_code(self):
        for _ in range(6):
            for shape, make in SHAPES.items():
                self.check(
                    lambda m: make(m, Noisy("x", XS), Noisy("y", XS[:12])),
                    list,
                    shape,
                )

    def test_sources_of_other_kinds(self):
        kinds = [tuple, range, set, collections.deque, dict.fromkeys]
        for kind in kinds:
            xs = range(20) if kind is range else kind(XS)
            for _ in range(8):
                for shape, make in SHAPES.items():
                    self.check(
                        lambda m: make(m, xs, xs), list, (shape, kind)
                    )

    def test_what_is_left(self):
        # What a taker that stops leaves of the adapter.
        for _ in range(12):
            for shape, make in SHAPES.items():
                for stop in (1, 3, 10):

                    def take(it):
                        it = iter(it)
                        out = []
                        for v in itertools.islice(it, stop):
                            out.append(v)
                        out.append("then")
                        out.extend(it)
                        out.append(next(it, "end"))
                        return out

                    self.check(
                        lambda m: make(m, XS, XS[::-1]), take, (shape, stop)
                    )


class Ends(unittest.TestCase):
    def test_raises(self):
        def fails(x):
            for _ in (1,):
                pass
            if x == 7:
                raise KeyError(x)
            return x

        def stops(x):
            for _ in (1,):
                pass
            if x == 7:
                raise StopIteration
            return x

        for _ in range(60):
            out = [0]
            ys = iter(XS)
            with self.assertRaises(KeyError):
                out.extend(zip(ys, map(fails, XS)))
            self.assertEqual(out, [0, *zip(range(7), range(7))])
            self.assertEqual(next(ys), 8)
            it = enumerate(map(fails, XS))
            with self.assertRaises(KeyError):
                list(it)
            self.assertEqual(next(it), (7, 8))
            ys = iter(XS)
            out = list(zip(ys, map(stops, XS)))
            self.assertEqual(out, list(zip(range(7), range(7))))
            self.assertEqual(next(ys), 8)
            self.assertEqual(
                list(itertools.chain(map(stops, XS), [1, 2])),
                [0, 1, 2, 3, 4, 5, 6, 1, 2],
            )
            it = itertools.takewhile(fails, [1, 2, 7, 3])
            with self.assertRaises(KeyError):
                list(it)
            self.assertEqual(list(it), [3])
            with self.assertRaises(KeyError):
                list(itertools.accumulate([1, 2], lambda a, b: fails(7)))
            with self.assertRaises(TypeError):
                list(itertools.starmap(fails, [(1,), (2,), (1, 2)]))
            with self.assertRaises(TypeError):
                list(itertools.starmap(fails, [(1,), 5]))

    def test_rows_of_changing_width(self):
        def many(*args):
            for _ in (1,):
                pass
            return args

        def opt(a, b=0):
            for _ in (1,):
                pass
            return a, b

        rows = [(1,), (1, 2), [3], "ab", (4,), {5: 0}]
        for _ in range(60):
            self.assertEqual(
                list(itertools.starmap(opt, rows)),
                [(1, 0), (1, 2), (3, 0), ("a", "b"), (4, 0), (5, 0)],
            )
            self.assertEqual(
                list(itertools.starmap(many, [*rows, (), (1, 2, 3, 4)])),
                [(1,), (1, 2), (3,), ("a", "b"), (4,), (5,), (), (1, 2, 3, 4)],
            )

    def test_zip_that_is_strict(self):
        for _ in range(60):
            with self.assertRaises(ValueError):
                list(zip([1, 2], map(work, [1, 2, 3]), strict=True))
            self.assertEqual(
                list(zip([1, 2], map(work, [1, 2]), strict=True)),
                [(1, 2), (2, 3)],
            )

    def test_answers_of_any_kind(self):
        answers = [1, 0, "", "a", None, [], [0], 2.5, 0.0, True, False]

        def ask(x):
            for _ in (1,):
                pass
            return x

        kept = [x for x in answers if x]
        for _ in range(60):
            self.assertEqual(list(filter(ask, answers)), kept)
            self.assertEqual(
                list(itertools.filterfalse(ask, answers)),
                [x for x in answers if not x],
            )
            self.assertEqual(list(itertools.takewhile(ask, answers)), [1])
            self.assertEqual(
                list(itertools.dropwhile(ask, answers)), answers[1:]
            )

    def test_callback_that_steps_its_own_adapter(self):
        for _ in range(60):
            out = []

            def peek(x):
                for _ in (1,):
                    pass
                if x == 3:
                    out.append(next(it))
                return x

            it = enumerate(map(peek, iter(range(8))))
            got = list(it)
            self.assertEqual(out, [(3, 4)])
            self.assertEqual(
                got,
                [(0, 0), (1, 1), (2, 2), (4, 3), (5, 5), (6, 6), (7, 7)],
            )

    def test_deque_seen_by_the_callback(self):
        for _ in range(60):
            d = collections.deque()

            def length(x):
                for _ in (1,):
                    pass
                return len(d)

            d.extend(map(length, range(6)))
            self.assertEqual(list(d), [0, 1, 2, 3, 4, 5])
            d = collections.deque(map(work, range(9)), 3)
            self.assertEqual(list(d), [7, 8, 9])

    def test_nothing_is_held(self):
        class Thing:
            pass

        def same(x):
            for _ in (1,):
                pass
            return x

        def second(a, b):
            for _ in (1,):
                pass
            return b

        def yes(x):
            for _ in (1,):
                pass
            return True

        def no(x):
            for _ in (1,):
                pass
            return False

        for _ in range(40):
            things = [Thing() for _ in range(5)]
            refs = [weakref.ref(t) for t in things]
            out = [
                list(enumerate(map(same, things))),
                list(zip(things, map(same, things))),
                list(itertools.accumulate(things, second)),
                list(map(second, things, things)),
                list(itertools.starmap(second, zip(things, things))),
                list(itertools.takewhile(yes, things)),
                list(itertools.filterfalse(no, things)),
                list(itertools.dropwhile(yes, things)),
                list(itertools.chain(map(same, things), things)),
                collections.deque(map(same, things)),
            ]
            self.assertEqual(len(out), 10)
            del out[:], things[:]
            gc.collect()
            self.assertEqual([r() for r in refs], [None] * 5)

    def test_tables_from_adapters(self):
        def same(x):
            for _ in (1,):
                pass
            return x

        class Key:
            def __init__(self, n):
                self.n = n

            def __eq__(self, other):
                log.append(("eq", self.n))
                return isinstance(other, Key) and self.n == other.n

            def __hash__(self):
                log.append(("hash", self.n))
                return 5

        keys = [1, "a", 1.0, None, (1, 2), "a", 2**70, True, b"x"]
        for _ in range(60):
            want = dict([(1, 7), ("a", 5), (None, 3), ((1, 2), 4)])
            want[2**70] = 6
            want[b"x"] = 8
            got = dict(zip(keys, map(same, range(9))))
            self.assertEqual(got, want)
            self.assertEqual(list(got), list(want))
            got = {"a": 1}
            got.update(enumerate(map(same, "xyz")))
            self.assertEqual(got, {"a": 1, 0: "x", 1: "y", 2: "z"})
            self.assertEqual(
                dict(map(same, ["ab", (1, 2), [3, 4], {5: 0, 6: 0}])),
                {"a": "b", 1: 2, 3: 4, 5: 6},
            )
            with self.assertRaises(ValueError):
                dict(map(same, [(1, 2), (1, 2, 3)]))
            self.assertEqual(
                collections.Counter(map(same, keys)),
                {1: 3, "a": 2, None: 1, (1, 2): 1, 2**70: 1, b"x": 1},
            )
            got = {1}
            got.update(map(same, keys), zip([3], map(same, [4])))
            self.assertEqual(got, {*keys, (3, 4)})
            got = set()
            got.update(array.array("i", [1, 2, 1]), array.array("d", [0.5]))
            self.assertEqual(got, {1, 2, 0.5})
            del log[:]
            ks = [Key(1), Key(2), Key(1)]
            self.assertEqual(len(dict(zip(ks, map(same, ks)))), 2)
            self.assertEqual(
                log,
                [
                    ("hash", 1),
                    ("hash", 2),
                    ("eq", 1),
                    ("hash", 1),
                    ("eq", 1),
                ],
            )
            with self.assertRaises(TypeError):
                set().update(map(same, [1, []]))

    def test_table_that_the_callback_changes(self):
        def note(x):
            for _ in (1,):
                pass
            d[x + 100] = len(d)
            return x

        for _ in range(60):
            d = {}
            d.update(zip(range(3), map(note, range(3))))
            self.assertEqual(d, {100: 0, 0: 0, 101: 2, 1: 1, 102: 4, 2: 2})

    def test_in_stops_at_the_item(self):
        for _ in range(60):
            it = map(work, XS)
            self.assertIn(5, it)
            self.assertEqual(next(it), 6)
            self.assertNotIn("x", it)
            self.assertEqual(next(it, None), None)
            self.assertIn((2, 3), enumerate(map(work, XS)))
            self.assertIn(4.0, map(work, XS))


def loop_whole(it):
    out = []
    for v in it:
        out.append(v)
    return out


def loop_pairs(it):
    out = []
    for a, b in it:
        out.append((b, a))
    return out


def loop_twice(it):
    out = []
    for v in it:
        out.append(v)
        if len(out) == 3:
            break
    out.append("then")
    for v in it:
        out.append(v)
    return out


def loop_gen(it):
    def gen():
        for v in it:
            yield v

    return list(gen())


LOOPS = {
    "whole": loop_whole,
    "twice": lambda it: loop_twice(iter(it)),
    "generator": loop_gen,
}
PAIRS = (
    "enumerate",
    "enumerate of a filter",
    "zip",
    "zip, calls first",
    "zip of two maps",
    "zip over one",
    "zip of an islice",
    "islice of an enumerate",
)


def look_at_frames():
    f = sys._getframe()
    while f is not None:
        f.f_lineno
        f = f.f_back


def raise_and_catch():
    try:
        raise KeyError(1)
    except KeyError as e:
        log.append(repr(e))


def run_a_generator():
    log.append(sum(x for x in iter([1, 2])))


def collect():
    gc.collect(0)


class Loops(unittest.TestCase):
    def check(self, make, take, name):
        ours, theirs = both(make, take)
        self.assertEqual(ours, theirs, name)

    def tearDown(self):
        global HOOK
        HOOK = None

    def test_loops_over_every_shape(self):
        global HOOK
        hooks = [None, look_at_frames, raise_and_catch, run_a_generator]
        for HOOK in [*hooks, collect, None]:
            for _ in range(15):
                for shape, make in SHAPES.items():
                    for name, take in LOOPS.items():
                        self.check(
                            lambda m: make(m, XS, XS[::-1]),
                            take,
                            (shape, name, HOOK),
                        )
                    if shape in PAIRS:
                        self.check(
                            lambda m: make(m, XS, XS[::-1]),
                            loop_pairs,
                            (shape, HOOK),
                        )

    def test_loops_over_other_sources(self):
        pairs = [([], XS), (XS, []), (XS, XS[:5]), (XS[:5], XS), ([1], [2])]
        for _ in range(40):
            for shape, make in SHAPES.items():
                for xs, ys in pairs:
                    self.check(
                        lambda m: make(m, xs, ys), loop_whole, shape
                    )
                self.check(
                    lambda m: make(m, Noisy("x", XS), Noisy("y", XS[:12])),
                    loop_whole,
                    shape,
                )
                self.check(
                    lambda m: make(m, set(XS), range(4, 20)),
                    loop_whole,
                    shape,
                )

    def test_raises_in_loops(self):
        error = None

        def fails(x):
            for _ in (1,):
                pass
            if x == 3:
                raise error(1)
            return x

        def whole(make):
            out = []
            it = make()
            try:
                for v in it:
                    out.append(v)
            except KeyError as e:
                out.append(e.args)
                tb = e.__traceback__
                while tb:
                    out.append(tb.tb_frame.f_code.co_name)
                    tb = tb.tb_next
                out.append(next(it, "end"))
            return out

        def pairs(make):
            out = []
            it = make()
            try:
                for a, b in it:
                    out.append((a, b))
            except KeyError as e:
                out.append(e.args)
                out.append(next(it, "end"))
            return out

        where = ["whole", "fails"]
        for _ in range(150):
            ys = [9, 8, 7, 6, 5]
            error = KeyError
            self.assertEqual(
                whole(lambda: enumerate(map(fails, range(5)))),
                [(0, 0), (1, 1), (2, 2), (1,), *where, (3, 4)],
            )
            self.assertEqual(
                whole(lambda: zip(ys, map(fails, range(5)))),
                [(9, 0), (8, 1), (7, 2), (1,), *where, (5, 4)],
            )
            self.assertEqual(
                pairs(lambda: zip(iter(ys), map(fails, range(5)))),
                [(9, 0), (8, 1), (7, 2), (1,), (5, 4)],
            )
            self.assertEqual(
                pairs(lambda: enumerate(map(fails, range(5)))),
                [(0, 0), (1, 1), (2, 2), (1,), (3, 4)],
            )
            self.assertEqual(
                whole(lambda: itertools.chain(map(fails, range(5)), "a")),
                [0, 1, 2, (1,), *where, 4],
            )
            self.assertEqual(
                whole(lambda: itertools.starmap(fails, zip(range(5)))),
                [0, 1, 2, (1,), *where, 4],
            )
            error = StopIteration
            self.assertEqual(
                whole(lambda: enumerate(map(fails, range(5)))),
                [(0, 0), (1, 1), (2, 2)],
            )
            self.assertEqual(
                pairs(lambda: zip(ys, map(fails, range(5)))),
                [(9, 0), (8, 1), (7, 2)],
            )
            self.assertEqual(
                whole(lambda: itertools.chain(map(fails, range(5)), "ab")),
                [0, 1, 2, "a", "b"],
            )
            self.assertEqual(
                whole(
                    lambda: enumerate(
                        itertools.chain(map(fails, range(5)), "ab")
                    )
                ),
                [(0, 0), (1, 1), (2, 2), (3, "a"), (4, "b")],
            )
            self.assertEqual(
                whole(
                    lambda: itertools.accumulate(
                        [2, 1, 3], lambda a, b: fails(b)
                    )
                ),
                [2, 1],
            )

    def test_sources_that_raise_or_step_the_adapter(self):
        def source(what):
            for x in range(5):
                if x == 3:
                    if what == "raise":
                        raise KeyError(small(x))
                    if what == "stop":
                        return small(x)
                    got.append(next(other))
                yield x

        def run(kind, what):
            nonlocal other
            del got[:]
            other = iter("abc")
            it = kind(source(what))
            try:
                for v in it:
                    got.append(v)
            except KeyError as e:
                got.append(e.args)
            got.append(next(it, "end"))
            return got[:]

        got = []
        other = None
        kinds = [
            lambda s: map(work, s),
            lambda s: itertools.takewhile(small, s),
            lambda s: itertools.dropwhile(lambda x: not small(x), s),
            lambda s: filter(small, s),
        ]
        for _ in range(60):
            for i, kind in enumerate(kinds):
                add = i == 0
                first = [x + add for x in range(3)]
                with self.subTest(i):
                    self.assertEqual(
                        run(kind, "raise"), [*first, (True,), "end"]
                    )
                    self.assertEqual(run(kind, "stop"), [*first, "end"])
                    self.assertEqual(
                        run(kind, "step"),
                        [*first, "a", 3 + add, 4 + add, "end"],
                    )

    def test_pairs_of_neighbours(self):
        def run(xs):
            out = []
            for a, b in itertools.pairwise(xs):
                out.append((a, b))
            return out

        for _ in range(60):
            for xs in (XS, each(XS), calls(XS, False), map(small, XS)):
                got = run(xs)
                self.assertEqual(len(got), len(XS) - 1)
            want = list(zip(XS, XS[1:]))
            self.assertEqual(run(XS), want)
            self.assertEqual(run(each(XS)), want)
            self.assertEqual(run(calls(XS, False)), want)
            self.assertEqual(run(calls([1], False)), [])

    def test_groups(self):
        def p_groupby(xs, key):
            out = []
            for x in xs:
                k = key(x)
                if not out or out[-1][0] != k:
                    out.append((k, []))
                out[-1][1].append(x)
            return out

        def third(x):
            for _ in (1,):
                pass
            if HOOK:
                HOOK()
            return x // 3

        def named(x):
            for _ in (1,):
                pass
            return [str(x // 2)]

        class Key:
            def __init__(self, n):
                self.n = n

            def __eq__(self, other):
                for _ in (1,):
                    pass
                return self.n == other.n

        def keyed(x):
            for _ in (1,):
                pass
            return Key(x // 4)

        def loops(xs, key):
            out = []
            for k, vs in itertools.groupby(xs, key):
                got = []
                for v in vs:
                    got.append(v)
                out.append((k, got))
            return out

        def first_two(xs, key):
            out = []
            for k, vs in itertools.groupby(xs, key):
                got = []
                for v in vs:
                    got.append(v)
                    if len(got) == 2:
                        break
                out.append((k, got))
            return out

        takers = [
            loops,
            lambda xs, key: [(k, list(vs)) for k, vs in
                             itertools.groupby(xs, key)],
            lambda xs, key: [(k, [*map(int, vs)]) for k, vs in
                             itertools.groupby(xs, key)],
            lambda xs, key: [(k, sorted(vs)) for k, vs in
                             itertools.groupby(xs, key)],
        ]
        global HOOK
        xs = list(range(14))
        for HOOK in (None, look_at_frames, run_a_generator, collect, None):
            for _ in range(40):
                for key in (third, named, keyed):
                    want = p_groupby(xs, key)
                    for take in takers:
                        self.assertEqual(take(xs, key), want)
                        self.assertEqual(take(each(xs), key), want)
                    self.assertEqual(
                        first_two(xs, key), [(k, v[:2]) for k, v in want]
                    )

    def test_groups_whose_key_raises_or_steps(self):
        def run(what):
            out = []

            def key(x):
                for _ in (1,):
                    pass
                if x == 3:
                    if what == "raise":
                        raise KeyError(x)
                    if what == "stop":
                        raise StopIteration
                    if what == "value":
                        out.append(next(vs, "none"))
                    if what == "group":
                        out.append(next(groups)[0])
                return x // 5

            groups = itertools.groupby(range(8), key)
            try:
                for k, vs in groups:
                    for v in vs:
                        out.append(v)
                    out.append("end")
            except KeyError as e:
                out.append(e.args)
                out.extend(vs)
            return out

        for _ in range(150):
            self.assertEqual(run("raise"), [0, 1, 2, (3,), 4])
            self.assertEqual(
                run("stop"), [0, 1, 2, "end", 5, 6, 7, "end"]
            )
            self.assertEqual(
                run("value"), [0, 1, 2, 4, 3, "end", 5, 6, 7, "end"]
            )
            self.assertEqual(run("group"), [0, 1, 2, 1, 3, "end"])

    def test_callback_that_steps_the_loops_own_adapter(self):
        def run(make, pairs):
            out = []

            def peek(x):
                for _ in (1,):
                    pass
                if x == 3:
                    out.append(next(it))
                return x

            it = make(peek)
            if pairs:
                for a, b in it:
                    out.append((a, b))
            else:
                for v in it:
                    out.append(v)
            return out

        xs = range(6)
        for _ in range(150):
            for pairs in (False, True):
                self.assertEqual(
                    run(lambda f: enumerate(map(f, iter(xs))), pairs),
                    [(0, 0), (1, 1), (2, 2), (3, 4), (4, 3), (5, 5)],
                )
                self.assertEqual(
                    run(lambda f: zip("abcdef", map(f, iter(xs))), pairs),
                    [
                        ("a", 0),
                        ("b", 1),
                        ("c", 2),
                        ("e", 4),
                        ("d", 3),
                        ("f", 5),
                    ],
                )
            self.assertEqual(
                run(lambda f: itertools.chain(map(f, xs), "ab"), False),
                [0, 1, 2, 4, 3, 5, "a", "b"],
            )

    def test_drain_whose_callback_steps_the_adapter(self):
        for _ in range(60):
            out = []

            def peek(x):
                for _ in (1,):
                    pass
                if x == 3:
                    out.append(next(it))
                return x

            it = zip("abcdef", map(peek, iter(range(6))))
            self.assertEqual(
                list(it),
                [("a", 0), ("b", 1), ("c", 2), ("d", 3), ("f", 5)],
            )
            self.assertEqual(out, [("e", 4)])

    def test_methods_as_callbacks(self):
        class Box:
            def __init__(self, n):
                self.n = n

            def add(self, x, y=0):
                for _ in (1,):
                    pass
                return self.n + x + y

        def run(f, xs, ys):
            out = []
            for i, v in enumerate(map(f, xs)):
                out.append((i, v))
            for v in map(f, xs, ys):
                out.append(v)
            for v in itertools.starmap(f, zip(xs, ys)):
                out.append(v)
            for v in itertools.starmap(f, [(x,) for x in xs]):
                out.append(v)
            return out

        for k in range(150):
            f = Box(k).add
            self.assertEqual(
                run(f, [1, 2], [3, 4]),
                [(0, k + 1), (1, k + 2)]
                + [k + 4, k + 6] * 2
                + [k + 1, k + 2],
            )
        with self.assertRaises(TypeError):
            run(lambda: None, [1], [2])

    def test_finalizers_in_loops(self):
        class Thing:
            def __init__(self, n):
                self.n = n

            def __del__(self):
                for _ in (1,):
                    pass
                seen.append(self.n)

        def make(x):
            for _ in (1,):
                pass
            return Thing(x)

        for _ in range(100):
            seen = []
            for i, t in enumerate(map(make, range(4))):
                seen.append((i, t.n))
            del t
            self.assertEqual(
                seen, [(0, 0), 0, (1, 1), 1, (2, 2), 2, (3, 3), 3]
            )
            seen = []
            for a, t in zip("abcd", map(make, range(4))):
                pass
            del t
            self.assertEqual(seen, [0, 1, 2, 3])

    def test_loops_over_a_map_of_functions_that_change(self):
        def one(x):
            for _ in (1,):
                pass
            return x + 1

        def two(x, by=2):
            for _ in (1,):
                pass
            return x * by

        def gen(x):
            yield x

        def run(f, xs):
            out = []
            for v in map(f, xs):
                out.append(v)
            for v in filter(f, xs):
                out.append(v)
            return out

        for _ in range(150):
            for xs in (XS, tuple(XS), range(20), set(XS), iter(XS)):
                again = xs if not hasattr(xs, "__next__") else ()
                self.assertEqual(
                    run(one, xs), [x + 1 for x in XS] + list(again)
                )
            self.assertEqual(
                run(two, XS), [x * 2 for x in XS] + [x for x in XS if x]
            )
            self.assertEqual(len(run(gen, XS)), 40)
        two.__defaults__ = (5,)
        self.assertEqual(run(two, [1, 2]), [5, 10, 1, 2])
        two.__defaults__ = None
        with self.assertRaises(TypeError):
            run(two, [1, 2])
        one.__code__ = two.__code__
        one.__defaults__ = (7,)
        self.assertEqual(run(one, [1, 2]), [7, 14, 1, 2])

    def test_list_that_grows_under_the_loop(self):
        def grow(x):
            for _ in (1,):
                pass
            if len(xs) < 30:
                xs.append(x + 1)
            return x

        for _ in range(60):
            xs = [0]
            self.assertEqual([v for v in map(grow, xs)], list(range(30)))


if __name__ == "__main__":
    unittest.main()
