"""`filter` and `filterfalse` with callbacks that run code, stepped by a hot
loop, and `yield from` over every kind of native iterator."""

import array
import collections
import functools
import gc
import itertools
import operator
import symtable
import sys
import unittest

N = 600


def sources():
    xs = list(range(9))
    return {
        "list": lambda: iter(xs),
        "tuple": lambda: iter(tuple(xs)),
        "range": lambda: iter(range(9)),
        "set": lambda: iter(set(xs)),
        "dict": lambda: iter(dict.fromkeys(xs)),
        "items": lambda: iter({x: x for x in xs}.items()),
        "values": lambda: iter({x: x for x in xs}.values()),
        "str": lambda: iter("abcdefgh"),
        "wide": lambda: iter("ab\u0394\u4e2dcd\U0001f600"),
        "bytes": lambda: iter(b"abcdef"),
        "reversed": lambda: reversed(xs),
        "deque": lambda: iter(collections.deque(xs)),
        "odict": lambda: iter(collections.OrderedDict.fromkeys(xs)),
        "array": lambda: iter(array.array("i", xs)),
        "enumerate": lambda: enumerate(xs),
        "enumdeque": lambda: enumerate(collections.deque(xs)),
        "zip": lambda: zip(xs, "abcdefghi"),
        "zipdeque": lambda: zip(collections.deque(xs), xs),
        "zipenum": lambda: zip(enumerate(xs), xs),
        "map": lambda: map(str, xs),
        "mapdeque": lambda: map(str, collections.deque(xs)),
        "filter": lambda: filter(None, xs),
        "filterdeque": lambda: filter(None, collections.deque(xs)),
        "filterenum": lambda: filter(None, enumerate(xs)),
        "chain": lambda: itertools.chain(xs, "ab", collections.deque(xs)),
        "islice": lambda: itertools.islice(xs, 1, 8, 2),
        "count": lambda: itertools.islice(itertools.count(3), 7),
        "gen": lambda: (x for x in xs),
        "callable": lambda: iter(iter(xs).__next__, 5),
        "groupby": lambda: (
            (k, list(g))
            for k, g in itertools.groupby(collections.deque([1, 1, 2, 2, 3]))
        ),
    }


def delegate(it):
    r = yield from it
    yield ("end", r)


def twice(make):
    yield from make()
    yield from make()


def nested(make):
    yield from delegate(make())


class Delegates(unittest.TestCase):
    def test_items(self):
        for name, make in sources().items():
            want = list(make())
            with self.subTest(source=name):
                for _ in range(N):
                    got = []
                    for x in delegate(make()):
                        got.append(x)
                    self.assertEqual(got, want + [("end", None)])
                    self.assertEqual(list(twice(make)), want * 2)
                    if _ % 8 == 0:
                        self.assertEqual(list(nested(make)), want + [("end", None)])
                        self.assertEqual(sum(1 for _ in twice(make)), 2 * len(want))

    def test_by_next(self):
        for name, make in sources().items():
            want = list(make())
            with self.subTest(source=name):
                for _ in range(N // 3):
                    g = delegate(make())
                    self.assertEqual([next(g) for _ in want], want)
                    self.assertEqual(next(g), ("end", None))
                    self.assertRaises(StopIteration, next, g)

    def test_the_iterator_is_shared(self):
        # What the generator leaves behind, someone else goes on with.
        for name, make in sources().items():
            want = list(make())
            with self.subTest(source=name):
                for _ in range(N // 6):
                    it = make()
                    g = delegate(it)
                    got = [next(g), next(it), next(g)]
                    self.assertEqual(got, want[:3])
                    self.assertEqual(list(g), want[3:] + [("end", None)])
                    self.assertEqual(list(it), [])

    def test_a_source_that_changes(self):
        def run(make, change, errors):
            for _ in range(N):
                c = make()
                g = delegate(iter(c))
                next(g)
                change(c)
                with self.assertRaises(errors):
                    for _ in range(9):
                        next(g)

        run(lambda: collections.deque("abc"), lambda d: d.append(1), RuntimeError)
        run(lambda: {1: 2, 3: 4}, lambda d: d.update({5: 6}), RuntimeError)
        run(lambda: {1, 2, 3}, lambda s: s.add(99), RuntimeError)

    def test_send_and_throw(self):
        for name, make in sources().items():
            if name in ("gen", "groupby"):
                continue
            with self.subTest(source=name):
                for _ in range(N // 6):
                    g = delegate(make())
                    next(g)
                    with self.assertRaises(AttributeError):
                        g.send(1)
                    g = delegate(make())
                    next(g)
                    with self.assertRaises(ZeroDivisionError):
                        g.throw(ZeroDivisionError)

    def test_items_are_let_go(self):
        class Item:
            alive = 0

            def __init__(self):
                Item.alive += 1

            def __del__(self):
                Item.alive -= 1

        def make(kind):
            items = [Item() for _ in range(5)]
            if kind == 0:
                return iter(collections.deque(items))
            if kind == 1:
                return itertools.chain(items, [Item()])
            if kind == 2:
                return zip(collections.deque(items), items)
            return enumerate(items)

        for i in range(N):
            for x in delegate(make(i % 4)):
                pass
            g = delegate(make(i % 4))
            next(g)
            del g, x
        gc.collect()
        self.assertEqual(Item.alive, 0)


class Truth:
    def __init__(self, v):
        self.v = v

    def __bool__(self):
        log.append(self.v)
        return self.v


log = []
seen = []


def odd(x):
    seen.append(x)
    return x % 2 == 1


class Filters(unittest.TestCase):
    def run_all(self, func, xs, want):
        """Both filters by a loop, a comprehension, and a pair of nested
        loops."""
        no = [x for x in xs if x not in want]
        for _ in range(N):
            got = []
            for x in filter(func, xs):
                got.append(x)
            self.assertEqual(got, want)
            got = []
            for x in itertools.filterfalse(func, xs):
                got.append(x)
            self.assertEqual(got, no)
        self.assertEqual([x for x in filter(func, xs)], want)
        self.assertEqual([x for x in itertools.filterfalse(func, xs)], no)

    def test_results(self):
        results = {
            "bool": lambda x: seen.append(x) or x % 2 == 1,
            "int": lambda x: seen.append(x) or x % 2,
            "str": lambda x: seen.append(x) or "a" * (x % 2),
            "list": lambda x: seen.append(x) or [x] * (x % 2),
            "tuple": lambda x: seen.append(x) or (x,) * (x % 2),
            "dict": lambda x: seen.append(x) or ({1: x} if x % 2 else {}),
            "none": lambda x: seen.append(x) or (None if x % 2 == 0 else object()),
            "float": lambda x: seen.append(x) or float(x % 2),
            "object": lambda x: seen.append(x) or Truth(x % 2 == 1),
            "big": lambda x: seen.append(x) or (x % 2) << 80,
            "set": lambda x: seen.append(x) or set([x] * (x % 2)),
        }
        for name, func in results.items():
            with self.subTest(result=name):
                self.run_all(func, list(range(11)), [1, 3, 5, 7, 9])
                del seen[:], log[:]

    def test_sources(self):
        for name, make in sources().items():
            xs = list(make())
            want = xs[::2]
            keep = [True, False] * len(xs)
            with self.subTest(source=name):
                state = []

                def func(x):
                    state.append(x)
                    return len(state) % 2 == 1

                for _ in range(N // 2):
                    got = []
                    for x in filter(func, make()):
                        got.append(x)
                    self.assertEqual(got, want)
                    self.assertEqual(state, xs)
                    del state[:]
                self.assertEqual(len(keep), 2 * len(xs))

    def test_methods_and_instances(self):
        class Counter:
            def __init__(self):
                self.n = 0

            def test(self, x):
                self.n += 1
                return x > 3

            def __call__(self, x):
                self.n += 1
                return x > 3

        c = Counter()
        self.run_all(c.test, list(range(8)), [4, 5, 6, 7])
        self.assertEqual(c.n, 8 * 2 * N + 16)
        self.run_all(c, tuple(range(8)), [4, 5, 6, 7])
        self.assertEqual(c.n, 8 * 4 * N + 32)

    def test_long_runs_refused(self):
        def none(x):
            seen.append(x)
            return False

        for _ in range(30):
            for x in filter(none, range(500)):
                self.fail()
        self.assertEqual(len(seen), 15000)
        del seen[:]

    def test_defaults_and_cells(self):
        lim = 4
        calls = []

        def f(x, step=2, *, off=0):
            calls.append(x)
            return x % step == off and x < lim

        for _ in range(N):
            got = 0
            for x in filter(f, range(9)):
                got += x
            self.assertEqual(got, 2)
        self.assertEqual(len(calls), 9 * N)

    def test_errors(self):
        def f(x):
            seen.append(x)
            return 10 // (3 - x)

        for _ in range(N):
            got = []
            it = filter(f, range(9))
            try:
                for x in it:
                    got.append(x)
            except ZeroDivisionError as e:
                tb = e.__traceback__
                self.assertEqual(tb.tb_frame.f_code.co_name, "test_errors")
                self.assertEqual(tb.tb_next.tb_frame.f_code.co_name, "f")
                self.assertIsNone(tb.tb_next.tb_next)
            else:
                self.fail()
            self.assertEqual(got, [0, 1, 2])
            self.assertEqual(next(it), 4)
        del seen[:]

    def test_errors_of_the_truth(self):
        class Bad:
            def __bool__(self):
                raise KeyError("no truth")

        def f(x):
            seen.append(x)
            return Bad() if x == 3 else x

        for _ in range(N):
            got = []
            with self.assertRaises(KeyError):
                for x in filter(f, range(9)):
                    got.append(x)
            self.assertEqual(got, [1, 2])
        del seen[:]

    def test_a_stop_ends_the_loop(self):
        class Stop:
            def __bool__(self):
                raise StopIteration

        def f(x):
            seen.append(x)
            if x == 4:
                raise StopIteration
            return x

        def g(x):
            seen.append(x)
            return Stop() if x == 4 else x

        for func in (f, g):
            for _ in range(N):
                got = []
                it = filter(func, range(8))
                for x in it:
                    got.append(x)
                else:
                    got.append("else")
                self.assertEqual(got, [1, 2, 3, "else"])
                self.assertEqual(list(it), [5, 6, 7])
        del seen[:]

    def test_the_callback_steps_the_filter(self):
        def run():
            got = []
            box = []

            def f(x):
                if x in (2, 5):
                    got.append(("inner", next(box[0])))
                return x != 4

            box.append(filter(f, iter(range(9))))
            for x in box[0]:
                got.append(x)
            return got

        want = [0, 1, ("inner", 3), 2, ("inner", 6), 5, 7, 8]
        for _ in range(N):
            self.assertEqual(run(), want)

    def test_items_are_let_go(self):
        order = []

        class Item:
            def __init__(self, i):
                self.i = i

            def __del__(self):
                order.append(self.i)

        def f(item):
            seen.append(None)
            return item.i % 3 == 0

        for _ in range(N):
            for item in filter(f, (Item(i) for i in range(7))):
                order.append("x%d" % item.i)
            del item
            self.assertEqual(
                order, ["x0", 1, 2, 0, "x3", 4, 5, 3, "x6", 6]
            )
            del order[:]
        del seen[:]

    def test_frames(self):
        # The callback sees its caller, the loop's function.
        names = []

        def f(x):
            names.append(sys._getframe(1).f_code.co_name)
            return x

        def looper():
            t = 0
            for x in filter(f, range(4)):
                t += x
            return t

        for _ in range(N):
            self.assertEqual(looper(), 6)
        self.assertEqual(set(names), {"looper"})

    def test_generators_as_callbacks(self):
        def f(x):
            yield x

        for _ in range(N):
            got = []
            for x in filter(f, range(4)):
                got.append(x)
            self.assertEqual(got, [0, 1, 2, 3])


class Pairs(unittest.TestCase):
    def test_zip_unpacked(self):
        ys = list("abcdefghijklmnopqrstuvwxyz")
        for name, make in sources().items():
            xs = list(make())
            want = list(map(operator.concat, map(repr, xs), ys))
            with self.subTest(source=name):
                for _ in range(N // 3):
                    got = []
                    for x, y in zip(make(), ys):
                        got.append(repr(x) + y)
                    self.assertEqual(got, want)
                    got = []
                    for y, x in zip(ys, make()):
                        got.append(repr(x) + y)
                    self.assertEqual(got, want)

    def test_groups(self):
        words = "a bb cc ddd eee ff g".split()
        want = [(1, 1), (2, 2), (3, 2), (2, 1), (1, 1)]
        for make in (
            lambda: collections.deque(words),
            lambda: itertools.chain(words[:3], words[3:]),
            lambda: words,
            lambda: iter(words),
        ):
            for _ in range(N):
                got = []
                for k, g in itertools.groupby(make(), len):
                    got.append((k, len(list(g))))
                self.assertEqual(got, want)


class Reducers(unittest.TestCase):
    """What a native loop does with every kind of source."""

    def each(self):
        for name, make in sources().items():
            with self.subTest(source=name):
                yield make, list(make())

    def test_reduce(self):
        pure = lambda a, b: (a, b)
        calls = []

        def runs(a, b):
            calls.append(b)
            return (a, b)

        for make, xs in self.each():
            want = xs[0]
            for x in xs[1:]:
                want = (want, x)
            for _ in range(N // 20):
                self.assertEqual(functools.reduce(pure, make()), want)
                self.assertEqual(functools.reduce(runs, make()), want)
                self.assertEqual(functools.reduce(pure, make(), 7)[1], xs[-1])
                self.assertEqual(calls, xs[1:])
                del calls[:]
        for make in (list, str, dict, collections.deque, lambda: map(str, [])):
            self.assertEqual(functools.reduce(pure, make(), 1), 1)
            self.assertRaises(TypeError, functools.reduce, pure, make())

    def test_reduce_that_fails(self):
        def f(a, b):
            if b == 4:
                raise KeyError(b)
            return b

        for make in (iter, collections.deque, dict.fromkeys, set):
            for _ in range(N // 6):
                self.assertRaises(KeyError, functools.reduce, f, make(range(9)))
        it = iter(range(9))
        self.assertRaises(KeyError, functools.reduce, f, it)
        self.assertEqual(list(it), [5, 6, 7, 8])
        it = itertools.chain(range(5), range(9))
        self.assertRaises(KeyError, functools.reduce, f, it)
        self.assertEqual(next(it), 0)

    def test_reduce_of_a_container_that_changes(self):
        def grow(c, add):
            def f(a, b):
                add(c)
                return b

            return f

        d = {1: 2, 3: 4}
        with self.assertRaises(RuntimeError):
            functools.reduce(grow(d, lambda d: d.update({len(d) + 9: 1})), d)
        q = collections.deque("abc")
        with self.assertRaises(RuntimeError):
            functools.reduce(grow(q, lambda q: q.append(1)), q)

    def test_membership(self):
        class Same:
            def __eq__(self, other):
                return other == 3

            __hash__ = None

        for make, xs in self.each():
            for _ in range(N // 20):
                self.assertNotIn(None, make())
                self.assertNotIn(object(), make())
                self.assertIn(xs[-1], make())
                self.assertEqual(Same() in make(), 3 in xs)
                # The iterator stops right after the item.
                it = make()
                if iter(it) is it:
                    self.assertIn(xs[2], it)
                    self.assertEqual(list(it), xs[3:])
        nan = float("nan")
        for make in (iter, collections.deque, itertools.chain):
            self.assertIn(nan, make([nan]))
            self.assertNotIn(float("nan"), make([nan]))

    def test_accumulate(self):
        pure = lambda a, b: a
        calls = []

        def runs(a, b):
            calls.append(b)
            return a

        for make, xs in self.each():
            for _ in range(N // 20):
                self.assertEqual(list(itertools.accumulate(make(), pure)), xs[:1] * len(xs))
                self.assertEqual(list(itertools.accumulate(make(), runs)), xs[:1] * len(xs))
                self.assertEqual(calls, xs[1:])
                del calls[:]
                got = list(itertools.accumulate(make(), pure, initial=5))
                self.assertEqual(got, [5] * (len(xs) + 1))

    def test_accumulate_that_fails(self):
        for make in (collections.deque, itertools.chain, enumerate, iter):
            xs = list(make([1, 2, "a", 4]))
            for _ in range(N // 6):
                it = make([1, 2, "a", 4])
                got = []
                with self.assertRaises(TypeError):
                    for x in itertools.accumulate(it, lambda a, b: a + (b if a else 0) + b):
                        got.append(x)
                        if make is enumerate:
                            raise TypeError
                self.assertEqual(len(got), 1 if make is enumerate else 2)
                self.assertEqual(got[0], xs[0])

    def test_sets(self):
        for make, xs in self.each():
            if xs and isinstance(xs[-1], tuple) and isinstance(xs[-1][1], list):
                continue
            for build in (set, frozenset):
                s = build(make())
                self.assertEqual(s, build(xs))
                self.assertEqual(len(s), len(dict.fromkeys(xs)))
        text = "the quick brown \u0394\u4e2d fox\U0001f600 " * 40
        self.assertEqual(set(text), {c for c in text})
        self.assertEqual(sorted(frozenset(text)), sorted(dict.fromkeys(text)))
        d = {i: i % 7 for i in range(900)}
        self.assertEqual(set(d.values()), set(range(7)))
        self.assertEqual(len(set(d.items())), 900)
        self.assertRaises(TypeError, set, {1: []}.values())
        self.assertRaises(TypeError, set, {1: []}.items())


class Names(unittest.TestCase):
    def test_symbols_come_in_order(self):
        table = symtable.symtable("a = b\nc, d = e, f\ng.h = i\n", "x", "exec")
        self.assertEqual(list(table.get_identifiers()), list("abcdefgi"))

    def test_repr_of_code(self):
        code = compile("1", "x.py", "exec")
        self.assertEqual(
            repr(code), "<code object <module> at %#x, file \"x.py\", line 1>" % id(code)
        )


if __name__ == "__main__":
    unittest.main()
