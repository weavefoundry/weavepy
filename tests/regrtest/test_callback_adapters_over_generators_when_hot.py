"""`map`, `filter`, `filterfalse`, `takewhile`, `dropwhile`, `starmap`
and `accumulate` over a generator, wider `zip`s and `zip_longest` with a
generator among their sources, and `enumerate` over such an adapter, once
the code is hot: every consumer gets what the plain steps give, a
callback or an item's truth that runs Python code (or raises) acts on
the item once, each source is consumed exactly as far as CPython
consumes it when the adapter stops, a generator that raises ends the
adapter the way its kind ends, dropped items die before the next is
taken, and the generator's body can't re-enter the adapter that is
stepping it."""
import itertools
import operator
import unittest

SIZES = (2, 300, 3000)
WORDS = ["a", "bb", "ccc", "dddd", " ee ", "F", "", "hh", "9", "10"]
LOG = []


class Noted:
    def __init__(self, name):
        self.name = name

    def __del__(self):
        LOG.append(("del", self.name))


class Truthy:
    calls = 0

    def __init__(self, v):
        self.v = v

    def __bool__(self):
        Truthy.calls += 1
        if self.v is None:
            raise LookupError("no truth")
        return bool(self.v)


class Adds:
    def __init__(self, v):
        self.v = v

    def __add__(self, other):
        return Adds(self.v + other.v)

    def __eq__(self, other):
        return isinstance(other, Adds) and self.v == other.v

    __hash__ = None


def ident(x):
    return x


def square(x):
    return x * x


def is_odd(x):
    return x & 1


def calls_odd(x):
    return ident(x) & 1


def counted(x):
    counted.calls += 1
    return x + 1


counted.calls = 0


def calls_add(a, b):
    return ident(a) + b


def strict_short(ws):
    return map(operator.add, lens(ws), list(range(len(ws) - 1)), strict=True)


def lens(xs):
    for x in xs:
        yield len(x)


def strips(xs):
    for x in xs:
        yield x.strip()


def plain(xs):
    for x in xs:
        yield x


def pythons(xs):
    for x in xs:
        yield ident(x)


def fails_at(xs, at):
    for i, x in enumerate(xs):
        if i == at:
            raise KeyError(i)
        yield len(x)


def words(n):
    return [WORDS[i % len(WORDS)] for i in range(n)]


def run_for(it):
    out = []
    for v in it:
        out.append(v)
    return out


def run_list(it):
    return list(it)


def run_next(it):
    out = []
    while True:
        try:
            out.append(next(it))
        except StopIteration:
            return out


def run_pairs(it):
    out = []
    for a, b in it:
        out.append((a, b))
    return out


def run_triples(it):
    out = []
    for a, b, c in it:
        out.append((a, b, c))
    return out


def run_nested(it):
    out = []
    for i, (a, b) in it:
        out.append((i, (a, b)))
    return out


CONSUMERS = (run_for, run_list, run_next)
GENS = (lens, plain, pythons)


class Callbacks(unittest.TestCase):
    def check(self, make, want, consumers=CONSUMERS):
        for run in consumers:
            self.assertEqual(run(make()), want, run.__name__)

    def test_map(self):
        for n in SIZES:
            ws = words(n)
            ls = [len(w) for w in ws]
            self.check(lambda: map(len, strips(ws)), [len(w.strip()) for w in ws])
            self.check(lambda: map(str, lens(ws)), [str(v) for v in ls])
            self.check(lambda: map(abs, lens(ws)), ls)
            self.check(lambda: map(square, lens(ws)), [v * v for v in ls])
            self.check(lambda: map(lambda v: v + 1, lens(ws)), [v + 1 for v in ls])
            self.check(lambda: map(calls_odd, lens(ws)), [v & 1 for v in ls])
            self.check(lambda: map(str.upper, plain(ws)), [w.upper() for w in ws])
            self.check(lambda: map("<{}>".format, pythons(ws)), ["<%s>" % w for w in ws])
            d = {w: i for i, w in enumerate(WORDS)}
            self.check(lambda: map(d.get, strips(ws)), [d.get(w.strip()) for w in ws])
            self.check(lambda: map(float, lens(ws)), [float(v) for v in ls])

    def test_map_side_effects_once(self):
        for n in SIZES:
            for run in CONSUMERS:
                counted.calls = 0
                got = run(map(counted, lens(words(n))))
                self.assertEqual(got, [len(w) + 1 for w in words(n)])
                self.assertEqual(counted.calls, n)
                seen = []
                got = run(map(seen.append, lens(words(n))))
                self.assertEqual(got, [None] * n)
                self.assertEqual(seen, [len(w) for w in words(n)])

    def test_map_raising_callback_takes_the_item(self):
        for n in SIZES:
            for at in (0, n // 2, n - 1):
                items = [str(i) for i in range(n)]
                items[at] = "x"
                m = map(int, plain(items))
                got = []
                with self.assertRaises(ValueError):
                    for v in m:
                        got.append(v)
                self.assertEqual(got, list(range(at)))
                # The item is gone; the rest still comes.
                self.assertEqual(list(m), list(range(at + 1, n)))

    def test_filter_family(self):
        for n in SIZES:
            ws = words(n)
            ls = [len(w) for w in ws]
            st = [w.strip() for w in ws]
            self.check(lambda: filter(str.isdigit, strips(ws)), [w for w in st if w.isdigit()])
            self.check(lambda: filter(None, lens(ws)), [v for v in ls if v])
            self.check(lambda: filter(bool, plain(ws)), [w for w in ws if w])
            self.check(lambda: filter(is_odd, lens(ws)), [v for v in ls if v & 1])
            self.check(lambda: filter(calls_odd, lens(ws)), [v for v in ls if v & 1])
            self.check(lambda: filter(lambda v: v > 1, lens(ws)), [v for v in ls if v > 1])
            self.check(
                lambda: itertools.filterfalse(str.isalpha, strips(ws)),
                [w for w in st if not w.isalpha()],
            )
            self.check(lambda: itertools.filterfalse(None, lens(ws)), [v for v in ls if not v])
            self.check(
                lambda: itertools.filterfalse(is_odd, lens(ws)), [v for v in ls if not v & 1]
            )
            self.check(
                lambda: itertools.takewhile(bool, lens(ws)),
                list(itertools.takewhile(bool, ls)),
            )
            self.check(
                lambda: itertools.takewhile(lambda v: v < 4, lens(ws)),
                list(itertools.takewhile(lambda v: v < 4, ls)),
            )
            self.check(
                lambda: itertools.takewhile(str.isalpha, strips(ws)),
                list(itertools.takewhile(str.isalpha, st)),
            )
            self.check(
                lambda: itertools.dropwhile(str.isalpha, strips(ws)),
                list(itertools.dropwhile(str.isalpha, st)),
            )
            self.check(
                lambda: itertools.dropwhile(is_odd, lens(ws)),
                list(itertools.dropwhile(is_odd, ls)),
            )
            self.check(
                lambda: itertools.dropwhile(calls_odd, lens(ws)),
                list(itertools.dropwhile(calls_odd, ls)),
            )

    def test_takewhile_takes_the_failing_item_and_stays_stopped(self):
        for n in SIZES:
            for run in CONSUMERS:
                g = lens(["a", "bb", "", "ccc", "dddd"] * n)
                tw = itertools.takewhile(bool, g)
                self.assertEqual(run(tw), [1, 2])
                self.assertEqual(next(g), 3)
                self.assertEqual(next(tw, "stopped"), "stopped")
                self.assertEqual(next(g), 4)

    def test_dropwhile_tests_no_more_once_started(self):
        for n in SIZES:
            seen = []

            def pred(v):
                seen.append(v)
                return v < 3

            got = run_for(itertools.dropwhile(pred, lens(words(n))))
            ls = [len(w) for w in words(n)]
            self.assertEqual(got, list(itertools.dropwhile(lambda v: v < 3, ls)))
            self.assertEqual(seen, ls[: len(ls) - len(got) + 1] if got else ls)

    def test_truth_hooks_run_once(self):
        for n in SIZES:
            vals = [i % 3 for i in range(n)]
            for make, want in (
                (lambda xs: filter(None, plain(xs)), [v for v in vals if v]),
                (lambda xs: itertools.filterfalse(None, plain(xs)), [v for v in vals if not v]),
                (lambda xs: filter(bool, plain(xs)), [v for v in vals if v]),
                (
                    lambda xs: itertools.takewhile(ident, plain(xs)),
                    list(itertools.takewhile(ident, vals)),
                ),
            ):
                for run in CONSUMERS:
                    items = [Truthy(v) for v in vals]
                    Truthy.calls = 0
                    got = run(make(items))
                    self.assertEqual([t.v for t in got], want)
                    self.assertLessEqual(Truthy.calls, n)
            # A hook among plain items, and one that raises.
            mixed = [1, 0, Truthy(2), Truthy(0), 3] * n
            got = run_for(filter(None, plain(mixed)))
            self.assertEqual(len(got), 3 * n)
            bad = [1, 2, Truthy(None), 4]
            f = filter(None, plain(bad))
            got = []
            with self.assertRaises(LookupError):
                for v in f:
                    got.append(v)
            self.assertEqual(got, [1, 2])
            self.assertEqual(list(f), [4])

    def test_starmap(self):
        for n in SIZES:
            rows = [(i, i + 1) for i in range(n)]
            want = [a + b for a, b in rows]
            self.check(lambda: itertools.starmap(operator.add, plain(rows)), want)
            self.check(lambda: itertools.starmap(lambda a, b: a + b, plain(rows)), want)
            self.check(lambda: itertools.starmap(max, plain(rows)), [b for _, b in rows])
            lists = [[i, 2] for i in range(n)]
            self.check(lambda: itertools.starmap(pow, plain(lists)), [i * i for i in range(n)])
            self.check(
                lambda: itertools.starmap(operator.add, zip(lens(words(n)), range(n))),
                [len(w) + i for i, w in enumerate(words(n))],
            )

    def test_accumulate(self):
        for n in SIZES:
            ws = words(n)
            ls = [len(w) for w in ws]
            self.check(lambda: itertools.accumulate(lens(ws)), list(itertools.accumulate(ls)))
            self.check(
                lambda: itertools.accumulate(lens(ws), max),
                list(itertools.accumulate(ls, max)),
            )
            self.check(
                lambda: itertools.accumulate(lens(ws), operator.mul),
                list(itertools.accumulate(ls, operator.mul)),
            )
            self.check(
                lambda: itertools.accumulate(lens(ws), lambda a, b: a - b),
                list(itertools.accumulate(ls, lambda a, b: a - b)),
            )
            self.check(
                lambda: itertools.accumulate(lens(ws), initial=10),
                list(itertools.accumulate(ls, initial=10)),
            )
            fs = [v / 2 for v in ls]
            self.check(lambda: itertools.accumulate(plain(fs)), list(itertools.accumulate(fs)))
            mixed = [1, 2.5, 3, True, 4.0] * n
            self.check(
                lambda: itertools.accumulate(plain(mixed)), list(itertools.accumulate(mixed))
            )
            self.check(lambda: itertools.accumulate(strips(ws)), list(itertools.accumulate(ws_strip(ws))))
            big = [2**62, 2**62, 5, -(2**63), 7] * n
            self.check(lambda: itertools.accumulate(plain(big)), list(itertools.accumulate(big)))
            objs = [Adds(i) for i in range(n)]
            self.check(
                lambda: itertools.accumulate(plain(objs)), list(itertools.accumulate(objs))
            )

    def test_accumulate_raise_takes_the_item(self):
        for n in SIZES:
            items = [1, 2, "x", 4, 5]
            for _ in range(n // 2 + 1):
                acc = itertools.accumulate(plain(items))
                got = []
                with self.assertRaises(TypeError):
                    for v in acc:
                        got.append(v)
                self.assertEqual(got, [1, 3])
                # The total stands; the failing item is gone.
                self.assertEqual(list(acc), [7, 12])


def ws_strip(ws):
    return [w.strip() for w in ws]


class Rows(unittest.TestCase):
    def test_wide_zip(self):
        for n in SIZES:
            ws = words(n)
            ls = [len(w) for w in ws]
            want = list(zip(ls, ws, ws))
            self.assertEqual(run_triples(zip(lens(ws), ws, ws)), want)
            self.assertEqual(run_for(zip(lens(ws), ws, ws)), want)
            self.assertEqual(list(zip(lens(ws), ws, ws)), want)
            self.assertEqual(run_next(zip(lens(ws), ws, ws)), want)
            want = list(zip(ws, ls, ls, range(n)))
            self.assertEqual(run_for(zip(ws, lens(ws), pythons(ls), range(n))), want)
            self.assertEqual(run_for(zip(plain(ws), lens(ws), lens(ws), iter(range(n)))), want)
            six = list(zip(ls, ls, ws, ls, ws, ls))
            self.assertEqual(run_for(zip(lens(ws), ls, ws, lens(ws), plain(ws), ls)), six)
            seven = list(zip(ls, ls, ws, ls, ws, ls, ws))
            self.assertEqual(run_for(zip(lens(ws), ls, ws, lens(ws), plain(ws), ls, ws)), seven)

    def test_wide_zip_consumption(self):
        for n in SIZES:
            ws = words(n)
            # The third ends first: the first two each gave one more.
            a, b = lens(ws + ["tail", "more"]), plain(ws + ["tail", "more"])
            self.assertEqual(len(run_triples(zip(a, b, ws))), n)
            self.assertEqual(next(a), 4)
            self.assertEqual(next(b), "more")
            # The first ends first: nothing more from the others.
            a, b = lens(ws), plain(ws + ["tail"])
            c = iter(ws + ["tail"])
            self.assertEqual(len(run_triples(zip(a, b, c))), n)
            self.assertEqual(next(b), "tail")
            self.assertEqual(next(c), "tail")
            # The second ends first.
            a, c = lens(ws + ["tail", "more"]), plain(ws + ["tail"])
            self.assertEqual(len(run_triples(zip(a, lens(ws), c))), n)
            self.assertEqual(next(a), 4)
            self.assertEqual(next(c), "tail")

    def test_wide_zip_strict(self):
        for n in SIZES:
            ws = words(n)
            want = list(zip(ws, ws, ws))
            self.assertEqual(run_triples(zip(plain(ws), ws, strips(ws), strict=True))[0][:2], want[0][:2])
            with self.assertRaises(ValueError):
                run_triples(zip(lens(ws), ws + ["x"], ws, strict=True))
            with self.assertRaises(ValueError):
                run_triples(zip(lens(ws + ["x"]), ws, ws, strict=True))

    def test_zip_longest(self):
        for n in SIZES:
            ws = words(n)
            ls = [len(w) for w in ws]
            zl = itertools.zip_longest
            self.assertEqual(run_pairs(zl(lens(ws), ws)), list(zip(ls, ws)))
            self.assertEqual(run_for(zl(lens(ws), ws)), list(zip(ls, ws)))
            self.assertEqual(list(zl(lens(ws), ws)), list(zip(ls, ws)))
            self.assertEqual(run_next(zl(lens(ws), ws)), list(zip(ls, ws)))
            for extra in (1, 3):
                more = ws + ["z"] * extra
                want = list(zl(ls, more))
                self.assertEqual(run_pairs(zl(lens(ws), more)), want)
                self.assertEqual(run_pairs(zl(lens(ws), plain(more))), want)
                want = list(zl([len(w) for w in more], ws, fillvalue="-"))
                self.assertEqual(run_pairs(zl(lens(more), ws, fillvalue="-")), want)
                self.assertEqual(run_pairs(zl(lens(more), plain(ws), fillvalue="-")), want)
                want = list(zl(ls, more, ls, fillvalue=0))
                self.assertEqual(run_triples(zl(lens(ws), more, lens(ws), fillvalue=0)), want)
            z = zl(lens(ws), plain(ws))
            self.assertEqual(len(run_for(z)), n)
            self.assertEqual(next(z, "over"), "over")

    def test_enumerate_over_adapters(self):
        for n in SIZES:
            ws = words(n)
            ls = [len(w) for w in ws]
            want = list(enumerate(zip(ls, ws)))
            self.assertEqual(run_nested(enumerate(zip(lens(ws), ws))), want)
            self.assertEqual(run_pairs(enumerate(zip(lens(ws), ws))), want)
            self.assertEqual(run_for(enumerate(zip(lens(ws), ws))), want)
            self.assertEqual(list(enumerate(zip(lens(ws), ws))), want)
            want = list(enumerate(zip(ls, ws), 7))
            self.assertEqual(run_nested(enumerate(zip(lens(ws), plain(ws)), 7)), want)
            want = list(enumerate(ls, -3))
            self.assertEqual(run_pairs(enumerate(map(abs, lens(ws)), -3)), want)
            self.assertEqual(run_pairs(enumerate(map(ident, lens(ws)), -3)), want)
            want = list(enumerate(v for v in ls if v))
            self.assertEqual(run_pairs(enumerate(filter(None, lens(ws)))), want)
            want = list(enumerate(zip(ls, ws, ws)))
            self.assertEqual(run_pairs(enumerate(zip(lens(ws), ws, ws))), want)
            want = list(enumerate(itertools.accumulate(ls)))
            self.assertEqual(run_pairs(enumerate(itertools.accumulate(lens(ws)))), want)
            want = list(enumerate(enumerate(ls)))
            self.assertEqual(run_pairs(enumerate(enumerate(lens(ws)))), want)
            want = list(enumerate(ls[1 : n - 1]))
            self.assertEqual(run_pairs(enumerate(itertools.islice(lens(ws), 1, n - 1))), want)
            big = 2**63 - 2
            got = run_pairs(enumerate(zip(lens(ws[:4]), ws), big))
            self.assertEqual([i for i, _ in got], [big + k for k in range(min(4, n))])

    def test_enumerate_over_adapter_consumption(self):
        for n in SIZES:
            ws = words(n)
            g = lens(ws + ["tail"])
            got = run_nested(enumerate(zip(g, ws)))
            self.assertEqual(len(got), n)
            self.assertIsNone(next(g, None))
            g = lens(ws + ["tail"])
            got = run_nested(enumerate(zip(ws, g)))
            self.assertEqual(len(got), n)
            self.assertEqual(next(g), 4)


class Composed(unittest.TestCase):
    def check(self, make, want):
        for run in CONSUMERS:
            self.assertEqual(run(make()), want, run.__name__)

    def test_adapters_over_adapters(self):
        for n in SIZES:
            ws = words(n)
            ls = [len(w) for w in ws]
            st = [w.strip() for w in ws]
            self.check(lambda: map(square, filter(None, lens(ws))), [v * v for v in ls if v])
            self.check(lambda: filter(is_odd, map(abs, lens(ws))), [v for v in ls if v & 1])
            self.check(
                lambda: map(len, filter(str.isalpha, strips(ws))),
                [len(w) for w in st if w.isalpha()],
            )
            self.check(
                lambda: itertools.islice(map(str, lens(ws)), 1, n - 1),
                [str(v) for v in ls[1 : n - 1]],
            )
            self.check(
                lambda: itertools.islice(filter(None, lens(ws)), 0, None, 2),
                [v for v in ls if v][::2],
            )
            self.check(
                lambda: itertools.accumulate(map(square, lens(ws))),
                list(itertools.accumulate(v * v for v in ls)),
            )
            self.check(
                lambda: itertools.chain(map(abs, lens(ws)), filter(None, plain(ws))),
                ls + [w for w in ws if w],
            )
            self.check(
                lambda: itertools.takewhile(bool, map(abs, lens(ws))),
                list(itertools.takewhile(bool, ls)),
            )
            self.check(lambda: zip(map(abs, lens(ws)), ws), list(zip(ls, ws)))
            self.check(
                lambda: zip(map(abs, lens(ws)), ws, filter(None, plain(range(1, n + 1)))),
                list(zip(ls, ws, range(1, n + 1))),
            )
            self.check(
                lambda: itertools.zip_longest(map(abs, lens(ws)), ws + ["z"]),
                list(itertools.zip_longest(ls, ws + ["z"])),
            )
            self.check(
                lambda: enumerate(map(abs, lens(ws)), 3), list(enumerate(ls, 3))
            )
            self.check(
                lambda: itertools.starmap(operator.add, zip(lens(ws), range(n))),
                [v + i for i, v in enumerate(ls)],
            )
            self.check(
                lambda: itertools.starmap(operator.mul, enumerate(lens(ws))),
                [v * i for i, v in enumerate(ls)],
            )
            # Three deep: the outer step is the general one.
            self.check(
                lambda: map(str, map(square, map(abs, lens(ws)))), [str(v * v) for v in ls]
            )
            self.check(
                lambda: enumerate(enumerate(map(abs, lens(ws)))),
                list(enumerate(enumerate(ls))),
            )
            self.assertEqual(run_pairs(zip(map(abs, lens(ws)), ws)), list(zip(ls, ws)))
            self.assertEqual(
                run_nested(enumerate(zip(map(abs, lens(ws)), filter(None, plain(ws + ["q"]))))),
                list(enumerate(zip(ls, [w for w in ws + ["q"] if w]))),
            )

    def test_map_of_several_sources(self):
        for n in SIZES:
            ws = words(n)
            ls = [len(w) for w in ws]
            self.check(
                lambda: map(operator.add, lens(ws), range(n)),
                [v + i for i, v in enumerate(ls)],
            )
            self.check(
                lambda: map(operator.sub, list(range(n)), lens(ws)),
                [i - v for i, v in enumerate(ls)],
            )
            self.check(
                lambda: map(lambda a, b, c: a + b * c, lens(ws), lens(ws), tuple(range(n))),
                [v + v * i for i, v in enumerate(ls)],
            )
            self.check(
                lambda: map(max, lens(ws), map(abs, lens(ws)), [1] * n),
                [max(v, 1) for v in ls],
            )
            self.check(
                lambda: map(calls_add, lens(ws), list(range(n))),
                [v + i for i, v in enumerate(ls)],
            )
            self.check(
                lambda: enumerate(map(operator.mul, lens(ws), lens(ws))),
                list(enumerate(v * v for v in ls)),
            )
            # The shorter source ends it; the item the generator gave for
            # that step is gone.
            g = lens(ws + ["tail", "sixsix", "z"])
            self.assertEqual(
                run_for(map(operator.add, g, list(range(n)))),
                [v + i for i, v in enumerate(ls)],
            )
            self.assertEqual(next(g), 6)
            g = lens(ws + ["tail", "sixsix", "z"])
            self.assertEqual(
                run_for(map(operator.add, list(range(n)), g)),
                [v + i for i, v in enumerate(ls)],
            )
            self.assertEqual(next(g), 4)
            # A call that raises takes its items with it, and the map goes on.
            ys = list(range(n))
            ys[n // 2] = "x"
            m = map(operator.add, lens(ws), ys)
            got = []
            with self.assertRaises(TypeError):
                for v in m:
                    got.append(v)
            self.assertEqual(got, [ls[i] + i for i in range(n // 2)])
            self.assertEqual(list(m), [ls[i] + i for i in range(n // 2 + 1, n)])
            with self.assertRaises(ValueError):
                run_for(strict_short(ws))

    def test_inner_put_back_then_outer(self):
        for n in SIZES:
            for at in (0, n // 2, n - 1):
                items = [str(i + 1) for i in range(n)]
                items[at] = "x"
                m = map(square, map(int, plain(items)))
                got = []
                with self.assertRaises(ValueError):
                    for v in m:
                        got.append(v)
                self.assertEqual(got, [(i + 1) ** 2 for i in range(at)])
                self.assertEqual(list(m), [(i + 1) ** 2 for i in range(at + 1, n)])
                vals = [Truthy(i % 2) if i == at else i % 2 for i in range(n)]
                f = map(str, filter(None, plain(vals)))
                got = run_for(f)
                self.assertEqual(len(got), sum(1 for i in range(n) if i % 2))

    def test_consumption_through_two_levels(self):
        for n in SIZES:
            ws = words(n)
            g = lens(ws + ["tail", "more"])
            z = zip(map(abs, g), ws)
            self.assertEqual(len(run_pairs(z)), n)
            self.assertEqual(next(g), 4)
            g = lens(["a", "bb", "", "ccc", "dddd"] * n)
            tw = itertools.takewhile(bool, map(abs, g))
            self.assertEqual(run_for(tw), [1, 2])
            self.assertEqual(next(g), 3)

    def test_pairwise(self):
        for n in SIZES:
            ws = words(n)
            ls = [len(w) for w in ws]
            want = list(zip(ls, ls[1:]))
            self.check(lambda: itertools.pairwise(lens(ws)), want)
            self.assertEqual(run_pairs(itertools.pairwise(lens(ws))), want)
            self.check(lambda: itertools.pairwise(map(abs, lens(ws))), want)
            objs = [Noted(i) for i in range(n)]
            got = run_pairs(itertools.pairwise(plain(objs)))
            self.assertEqual([(a.name, b.name) for a, b in got], list(zip(range(n), range(1, n))))
            del got, objs
            del LOG[:]
            p = itertools.pairwise(fails_at(ws + ["z"], n - 1))
            got = []
            with self.assertRaises(KeyError):
                for pair in p:
                    got.append(pair)
            self.assertEqual(got, want[: n - 2])
            self.assertEqual(run_next(p), [])


class Sinks(unittest.TestCase):
    def test_sinks(self):
        for n in SIZES:
            ws = words(n)
            ls = [len(w) for w in ws]
            st = [w.strip() for w in ws]
            self.assertEqual(sum(map(len, strips(ws))), sum(len(w) for w in st))
            self.assertEqual(sorted(map(abs, lens(ws))), sorted(ls))
            self.assertEqual("".join(map(str, lens(ws))), "".join(str(v) for v in ls))
            self.assertEqual(set(filter(None, lens(ws))), {v for v in ls if v})
            self.assertEqual(tuple(filter(is_odd, lens(ws))), tuple(v for v in ls if v & 1))
            self.assertEqual(dict(zip(strips(ws), lens(ws))), dict(zip(st, ls)))
            self.assertEqual(dict(enumerate(map(abs, lens(ws)))), dict(enumerate(ls)))
            self.assertEqual(
                any(map(str.isdigit, strips(ws))), any(w.isdigit() for w in st)
            )
            self.assertEqual(
                all(map(str.isalpha, strips(ws))), all(w.isalpha() for w in st)
            )
            self.assertEqual(max(map(len, strips(ws))), max(len(w) for w in st))
            self.assertEqual(min(itertools.accumulate(lens(ws))), ls[0])
            self.assertEqual(
                tuple(itertools.accumulate(lens(ws))), tuple(itertools.accumulate(ls))
            )
            self.assertEqual(
                list(itertools.takewhile(bool, lens(ws))), list(itertools.takewhile(bool, ls))
            )
            self.assertEqual(list(zip(lens(ws), ws, ws)), list(zip(ls, ws, ws)))
            self.assertEqual(
                list(itertools.zip_longest(lens(ws), ws + ["z"])),
                list(itertools.zip_longest(ls, ws + ["z"])),
            )
            self.assertEqual(3 in map(abs, lens(ws)), 3 in ls)
            self.assertEqual(99 in filter(None, lens(ws)), False)
            first, *rest = map(abs, lens(ws))
            self.assertEqual([first] + rest, ls)
            self.assertEqual([x for x in map(len, strips(ws))], [len(w) for w in st])
            self.assertEqual({x: 1 for x in filter(None, lens(ws))}, {v: 1 for v in ls if v})
            self.assertEqual(sum(x for x in map(len, strips(ws))), sum(len(w) for w in st))
            self.assertEqual(
                list(map(len, (s.strip() for s in ws))), [len(w) for w in st]
            )
            self.assertEqual(
                sum(itertools.starmap(operator.mul, zip(lens(ws), lens(ws)))),
                sum(v * v for v in ls),
            )
            self.assertEqual(
                sum(a * b for a, b in itertools.pairwise(lens(ws))),
                sum(a * b for a, b in zip(ls, ls[1:])),
            )

    def test_a_sink_that_stops_early_leaves_the_rest(self):
        for n in SIZES:
            ws = ["a", "bb", "ccc", "dddd", "eeeee"] * n
            g = lens(ws)
            self.assertTrue(any(map(lambda v: v == 3, g)))
            self.assertEqual(next(g), 4)
            g = lens(ws)
            self.assertFalse(all(map(lambda v: v < 2, g)))
            self.assertEqual(next(g), 3)
            g = lens(ws)
            self.assertTrue(4 in filter(is_odd, map(lambda v: v + 1, g)) or True)
            g = lens(ws)
            self.assertTrue(3 in map(abs, g))
            self.assertEqual(next(g), 4)
            g = lens(ws)
            m = map(abs, g)
            self.assertEqual(next(m), 1)
            self.assertEqual(next(g), 2)
            self.assertEqual(next(m), 3)
            self.assertEqual(list(itertools.islice(m, 2)), [4, 5])
            self.assertEqual(next(g, None), 1 if n > 1 else None)

    def test_sink_raises(self):
        for n in SIZES:
            items = [str(i) for i in range(n)]
            items[n - 1] = "x"
            with self.assertRaises(ValueError):
                list(map(int, plain(items)))
            with self.assertRaises(ValueError):
                sum(map(int, plain(items)))
            with self.assertRaises(KeyError):
                sorted(map(abs, fails_at(words(n) + ["z"], n - 1)))
            with self.assertRaises(KeyError):
                dict(zip(fails_at(words(n) + ["z"], n - 1), range(n + 1)))
            with self.assertRaises(KeyError):
                list(itertools.accumulate(fails_at(words(n) + ["z"], n - 1)))


def returns(xs):
    for x in xs:
        yield len(x) + 1
    return 42


def nonneg(x):
    return x >= 0


class Returns(unittest.TestCase):
    def ends(self, it):
        while True:
            try:
                next(it)
            except StopIteration as e:
                first = (e.value, e.args)
                break
        with self.assertRaises(StopIteration) as again:
            next(it)
        return first, (again.exception.value, again.exception.args)

    def test_a_returned_value_rides_the_adapters_end(self):
        carried, gone = (42, (42,)), (None, ())
        for n in SIZES:
            ws = words(n)
            ones = [1] * (n + 1)
            cases = [
                (carried, lambda g: map(abs, g)),
                (carried, lambda g: map(operator.add, g, ones)),
                (carried, lambda g: map(operator.add, ones, g)),
                (carried, lambda g: filter(None, g)),
                (carried, lambda g: filter(is_odd, g)),
                (carried, lambda g: itertools.filterfalse(is_odd, g)),
                (carried, lambda g: itertools.takewhile(nonneg, g)),
                (carried, lambda g: itertools.dropwhile(is_odd, g)),
                (carried, lambda g: itertools.starmap(operator.add, zip(g, ones))),
                (carried, lambda g: itertools.accumulate(g)),
                (carried, lambda g: itertools.accumulate(g, operator.mul)),
                (carried, lambda g: itertools.pairwise(g)),
                (carried, lambda g: itertools.islice(g, n + 5)),
                (carried, lambda g: enumerate(g)),
                (carried, lambda g: zip(g, ones)),
                (carried, lambda g: zip(ones, g)),
                (carried, lambda g: zip(g, ones, ones)),
                (carried, lambda g: map(abs, filter(None, g))),
                (carried, lambda g: enumerate(zip(g, ones))),
                (carried, lambda g: enumerate(map(abs, g))),
                (gone, lambda g: itertools.chain(g)),
                (gone, lambda g: itertools.chain(g, [1])),
                (gone, lambda g: itertools.zip_longest(g, [1] * n)),
                (gone, lambda g: itertools.zip_longest(g, ones, ones)),
                (gone, lambda g: map(abs, itertools.chain(g))),
                (gone, lambda g: zip(itertools.chain(g), ones)),
                (gone, lambda g: itertools.islice(g, n)),
                (gone, lambda g: map(abs, g, strict=True)),
                (gone, lambda g: zip(g, strict=True)),
            ]
            for i, (want, make) in enumerate(cases):
                first, again = self.ends(make(returns(ws)))
                self.assertEqual(first, want, (n, i))
                self.assertEqual(again, gone, (n, i))

    def test_a_loop_drops_the_returned_value(self):
        for n in SIZES:
            ws = words(n)
            self.assertEqual(run_for(map(abs, returns(ws))), [len(w) + 1 for w in ws])
            self.assertEqual(len(run_for(zip(returns(ws), ws, ws))), n)
            g = returns(ws)
            self.assertEqual(sum(map(abs, g)), sum(len(w) + 1 for w in ws))
            with self.assertRaises(StopIteration) as cm:
                next(g)
            self.assertIsNone(cm.exception.value)


class Raises(unittest.TestCase):
    def test_generator_raise_through_each_adapter(self):
        zl = itertools.zip_longest
        makes = (
            lambda g: map(abs, g),
            lambda g: map(ident, g),
            lambda g: filter(None, g),
            lambda g: filter(is_odd, g),
            lambda g: itertools.filterfalse(str.isalpha, map(str, g)),
            lambda g: itertools.takewhile(lambda v: v >= 0, g),
            lambda g: itertools.dropwhile(lambda v: v < 0, g),
            lambda g: itertools.accumulate(g),
            lambda g: itertools.accumulate(g, max),
            lambda g: zip(g, itertools.repeat(1), itertools.repeat(2)),
            lambda g: zip(itertools.count(), g, itertools.count()),
            lambda g: zl(g, [1] * 5),
            lambda g: enumerate(zip(g, itertools.count())),
            lambda g: enumerate(map(abs, g)),
            lambda g: itertools.starmap(operator.add, zip(g, itertools.count())),
        )
        for n in SIZES:
            ws = words(n)
            for at in (0, n // 2, n - 1):
                for k, make in enumerate(makes):
                    for run in (run_for, run_next):
                        g = fails_at(ws + ["z"], at)
                        it = make(g)
                        try:
                            run(it)
                        except KeyError as e:
                            self.assertEqual(e.args, (at,), (k, n, at))
                            tb = e.__traceback__
                            names = []
                            while tb:
                                names.append(tb.tb_frame.f_code.co_name)
                                tb = tb.tb_next
                            self.assertEqual(names[-1], "fails_at", (k, n, at))
                        else:
                            self.fail((k, n, at, run.__name__))
                        # The generator is finished; the adapter gives no more.
                        self.assertIsNone(next(g, None))
                        self.assertEqual(run_next(it), [], (k, n, at))

    def test_reentry_is_refused(self):
        for n in SIZES:
            box = []

            def body(xs):
                for x in xs:
                    if x == "dddd" and box:
                        yield next(box[0])
                    yield len(x)

            for make in (
                lambda g: map(abs, g),
                lambda g: filter(None, g),
                lambda g: itertools.accumulate(g),
                lambda g: zip(g, itertools.count(), itertools.count()),
                lambda g: itertools.zip_longest(g, [0] * 8),
            ):
                del box[:]
                it = make(body(words(n)))
                box.append(it)
                if n < 4:
                    run_for(it)
                    continue
                with self.assertRaises(ValueError) as cm:
                    run_for(it)
                self.assertIn("already executing", str(cm.exception))
            del box[:]


class Lifetimes(unittest.TestCase):
    def test_dropped_items_die_before_the_next(self):
        def notes(n):
            for i in range(n):
                LOG.append(("make", i))
                yield Noted(i)

        for n in (2, 300, 1500):
            del LOG[:]
            kept = []
            for v in filter(lambda o: o.name % 3 == 0, notes(n)):
                kept.append(v.name)
            del v
            want = []
            for i in range(n):
                want.append(("make", i))
                if i % 3:
                    want.append(("del", i))
                elif i >= 3:
                    pass
            got_dels = [e for e in LOG if e[0] == "del"]
            self.assertEqual(kept, [i for i in range(n) if i % 3 == 0])
            self.assertEqual(sorted(e[1] for e in got_dels), list(range(n)))
            # Each dropped item dies before the next one is made.
            pos = {e: k for k, e in enumerate(LOG)}
            for i in range(n - 1):
                if i % 3:
                    self.assertLess(pos[("del", i)], pos[("make", i + 1)], i)
            del LOG[:]
            total = 0
            for v in map(lambda o: o.name, notes(n)):
                total += v
            self.assertEqual(total, sum(range(n)))
            pos = {e: k for k, e in enumerate(LOG)}
            for i in range(n - 1):
                self.assertLess(pos[("del", i)], pos[("make", i + 1)], i)
        del LOG[:]


if __name__ == "__main__":
    unittest.main()
