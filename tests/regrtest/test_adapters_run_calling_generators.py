"""Loops over adapters whose generators call functions.

A loop may run its adapter's generator itself and hand the adapter each item
it gives. What the loop sees, the order in which the sources and callbacks
run, and what an error leaves behind have to be the adapter's own.
"""

import itertools
import operator
import signal
import sys
import traceback
import unittest

ROUNDS = 400


def plain(x):
    return helper(x) - 1


def helper(x, *rest, step=1):
    return x + step


class Box:
    def __init__(self, v):
        self.v = v

    def get(self):
        return self.v

    @property
    def twice(self):
        return self.get() * 2


def calls(n):
    for i in range(n):
        yield plain(i)


def methods(n):
    boxes = [Box(i) for i in range(n)]
    for b in boxes:
        yield b.get()


def texts(n):
    for i in range(n):
        yield str(plain(i)).join(("<", ">"))


def guarded(n, log):
    try:
        for i in range(n):
            yield plain(i)
    finally:
        log.append("closed")


def tree(lo, hi):
    if lo < hi:
        mid = (lo + hi) // 2
        yield from tree(lo, mid)
        yield plain(mid)
        yield from tree(mid + 1, hi)


def looped(lo, hi):
    if lo < hi:
        mid = (lo + hi) // 2
        for x in looped(lo, mid):
            yield x
        yield plain(mid)
        for x in looped(mid + 1, hi):
            yield x


SOURCES = {
    "calls": calls,
    "methods": methods,
    "tree": lambda n: tree(0, n),
    "looped": lambda n: looped(0, n),
    "closing": lambda n: guarded(n, []),
}


def even(x):
    return x % 2 == 0


# Each adapter as a loop of its own, so that each compiles for its kind.
def l_enumerate(g):
    out = []
    for i, x in enumerate(g):
        out.append((i, x))
    return out


def l_enumerate_whole(g):
    out = []
    for p in enumerate(g, 5):
        out.append(p)
    return out


def l_zip(g):
    out = []
    for x, y in zip(g, range(100, 200)):
        out.append((x, y))
    return out


def l_zip_second(g):
    out = []
    for x, y in zip(range(100, 200), g):
        out.append((x, y))
    return out


def l_zip_three(g):
    out = []
    for x, y, z in zip([1, 2, 3, 4, 5, 6, 7, 8], g, "abcdefgh"):
        out.append((x, y, z))
    return out


def l_zip_same(g):
    out = []
    for x, y in zip(g, g):
        out.append((x, y))
    return out


def l_zip_two(g):
    out = []
    for x, y in zip(g, methods(5)):
        out.append((x, y))
    return out


def l_map_str(g):
    out = []
    for s in map(str, g):
        out.append(s)
    return out


def l_map_call(g):
    out = []
    for s in map(plain, g):
        out.append(s)
    return out


def l_map_two(g):
    out = []
    for s in map(operator.add, g, range(50)):
        out.append(s)
    return out


def l_filter(g):
    out = []
    for x in filter(even, g):
        out.append(x)
    return out


def l_filter_none(g):
    out = []
    for x in filter(None, g):
        out.append(x)
    return out


def l_filterfalse(g):
    out = []
    for x in itertools.filterfalse(lambda v: v < 3, g):
        out.append(x)
    return out


def l_takewhile(g):
    out = []
    for x in itertools.takewhile(lambda v: v < 5, g):
        out.append(x)
    return out, next(g, "over")


def l_dropwhile(g):
    out = []
    for x in itertools.dropwhile(lambda v: v < 5, g):
        out.append(x)
    return out


def l_islice(g):
    out = []
    for x in itertools.islice(g, 1, 6, 2):
        out.append(x)
    return out, next(g, "over")


def l_chain(g):
    out = []
    for x in itertools.chain([7], g, calls(2), (), methods(1)):
        out.append(x)
    return out


def l_chain_iter(g):
    out = []
    for x in itertools.chain.from_iterable([g, calls(2)]):
        out.append(x)
    return out


def l_accumulate(g):
    out = []
    for x in itertools.accumulate(g):
        out.append(x)
    return out


def l_accumulate_from(g):
    out = []
    for x in itertools.accumulate(g, operator.sub, initial=9):
        out.append(x)
    return out


def l_pairwise(g):
    out = []
    for a, b in itertools.pairwise(g):
        out.append((a, b))
    return out


def l_starmap(g):
    out = []
    for x in itertools.starmap(pow, ((v, 2) for v in g)):
        out.append(x)
    return out


def l_longest(g):
    out = []
    for x, y in itertools.zip_longest(g, "ab", fillvalue="-"):
        out.append((x, y))
    return out


def l_groupby(g):
    out = []
    for k, grp in itertools.groupby(g, lambda v: v // 3):
        out.append((k, list(grp)))
    return out


def l_nested(g):
    out = []
    for i, x in enumerate(filter(even, g)):
        out.append((i, x))
    return out


def l_nested_zip(g):
    out = []
    for i, (x, y) in enumerate(zip(g, "abcdefghij")):
        out.append((i, x, y))
    return out


def l_nested_map(g):
    out = []
    for x in itertools.islice(map(str, g), 4):
        out.append(x)
    return out, next(g, "over")


LOOPS = {k[2:]: v for k, v in globals().items() if k.startswith("l_")}


def by_hand(loop, items):
    """What `loop` gives for a list's iterator of the same items."""
    return loop(iter(items))


class AdapterLoops(unittest.TestCase):
    def test_every_adapter_over_every_source(self):
        for name, loop in LOOPS.items():
            for sname, source in SOURCES.items():
                want = {n: by_hand(loop, list(range(n))) for n in (0, 1, 4, 9)}
                with self.subTest(adapter=name, source=sname):
                    for turn in range(60):
                        for n, items in want.items():
                            self.assertEqual(loop(source(n)), items)

    def test_strings(self):
        def loop(g):
            out = []
            for i, s in enumerate(map(str.upper, g)):
                out.append(s)
            return "".join(out)

        want = "".join("<%d>" % i for i in range(6))
        for _ in range(ROUNDS):
            self.assertEqual(loop(texts(6)), want)

    def test_order_of_sources(self):
        # A cursor before the generator gives its item first, and one
        # after it once the generator has run.
        def grows(xs, n):
            for i in range(n):
                xs.append(plain(i))
                yield len(xs)

        def before(n):
            xs = [0]
            out = []
            for x, y in zip(xs, grows(xs, n)):
                out.append((x, y))
            return out

        def after(n):
            xs = []
            out = []
            for y, x in zip(grows(xs, n), xs):
                out.append((x, y))
            return out

        for _ in range(ROUNDS):
            self.assertEqual(before(3), [(0, 2), (0, 3), (1, 4)])
            self.assertEqual(after(3), [(0, 1), (1, 2), (2, 3)])

    def test_first_source_ends_first(self):
        def loop(xs, g):
            n = 0
            for x, y in zip(xs, g):
                n += 1
            return n, next(g)

        for _ in range(ROUNDS):
            self.assertEqual(loop([1, 2], calls(9)), (2, 2))

    def test_second_source_ends_first(self):
        def loop(g, xs):
            n = 0
            for x, y in zip(g, xs):
                n += 1
            return n, next(g)

        for _ in range(ROUNDS):
            self.assertEqual(loop(calls(9), [1, 2]), (2, 3))

    def test_adapter_used_after_break(self):
        def loop(a):
            for x in a:
                if x == 2 or x == (2, 2):
                    break
            return next(a)

        for _ in range(ROUNDS):
            self.assertEqual(loop(enumerate(calls(9))), (3, 3))
            self.assertEqual(loop(itertools.chain(calls(9))), 3)
            self.assertEqual(loop(itertools.islice(calls(9), 7)), 3)
            self.assertEqual(loop(filter(even, calls(9))), 4)
            self.assertEqual(loop(zip(calls(9), calls(9))), (3, 3))

    def test_generator_reached_by_the_body(self):
        def loop():
            g = calls(12)
            out = []
            for i, x in enumerate(g):
                out.append((i, x, next(g)))
            return out

        for _ in range(ROUNDS):
            self.assertEqual(loop(), [(i, 2 * i, 2 * i + 1) for i in range(6)])

    def test_adapter_reached_by_its_generator(self):
        def bad(holder):
            yield plain(1)
            try:
                next(holder[0])
            except ValueError as e:
                yield str(e)
            yield plain(3)

        def loop(make):
            holder = []
            a = make(bad(holder))
            holder.append(a)
            out = []
            for x in a:
                out.append(x)
            return out

        said = "generator already executing"
        for _ in range(ROUNDS):
            self.assertEqual(loop(enumerate), [(0, 1), (1, said), (2, 3)])
            self.assertEqual(loop(itertools.chain), [1, said, 3])
            self.assertEqual(loop(lambda g: map(str, g)), ["1", said, "3"])


class Errors(unittest.TestCase):
    def test_raise_in_the_generator(self):
        def bad(n):
            for i in range(n):
                yield plain(i)
            raise KeyError(plain(n))

        def loop(a):
            out = []
            try:
                for x in a:
                    out.append(x)
            except KeyError as e:
                return out, e
            return out, None

        makes = [
            (enumerate, [(0, 0), (1, 1)]),
            (lambda g: zip(g, "abc"), [(0, "a"), (1, "b")]),
            (lambda g: zip("abc", g), [("a", 0), ("b", 1)]),
            (lambda g: map(str, g), ["0", "1"]),
            (lambda g: filter(None, g), [1]),
            (lambda g: itertools.chain(g, [5]), [0, 1]),
            (lambda g: itertools.islice(g, 9), [0, 1]),
            (itertools.pairwise, [(0, 1)]),
            (itertools.accumulate, [0, 1]),
            (lambda g: enumerate(map(str, g)), [(0, "0"), (1, "1")]),
        ]
        for _ in range(ROUNDS):
            for make, want in makes:
                got, e = loop(make(bad(2)))
                self.assertEqual(got, want)
                self.assertEqual(e.args, (2,))
                names = [f.name for f in traceback.extract_tb(e.__traceback__)]
                self.assertEqual(names, ["loop", "bad"])

    def test_adapter_after_a_raise(self):
        def bad():
            yield plain(0)
            raise KeyError

        def loop(a):
            try:
                for x in a:
                    pass
            except KeyError:
                return list(a)

        for _ in range(ROUNDS):
            xs = iter(range(9))
            self.assertEqual(loop(itertools.chain(bad(), [5, 6])), [5, 6])
            self.assertEqual(loop(enumerate(bad())), [])
            self.assertEqual(loop(zip(xs, bad())), [])
            # The item that the raise dropped, and the one that found the
            # generator over.
            self.assertEqual(next(xs), 3)

    def test_raise_in_the_callback(self):
        def loop(g):
            out = []
            try:
                for x in map(int, g):
                    out.append(x)
            except ValueError:
                return out, list(g)

        def words():
            for w in ("1", "2", "x", "3", "4"):
                yield w.strip()

        for _ in range(ROUNDS):
            self.assertEqual(loop(words()), ([1, 2], ["3", "4"]))

    def test_stop_iteration_inside(self):
        def bad():
            yield plain(1)
            next(iter(()))

        def loop(a):
            try:
                for x in a:
                    pass
            except RuntimeError as e:
                return type(e.__cause__)

        for _ in range(ROUNDS):
            self.assertIs(loop(enumerate(bad())), StopIteration)
            self.assertIs(loop(itertools.chain(bad())), StopIteration)

    def test_handled_exception_in_the_body(self):
        def tries(n):
            for i in range(n):
                try:
                    if plain(i) % 2:
                        raise ValueError(i)
                    yield plain(i)
                except ValueError as e:
                    yield -plain(e.args[0])

        def loop(n):
            out = []
            for i, x in enumerate(tries(n)):
                out.append(x)
                self.assertIsNone(sys.exception())
            return out

        for _ in range(ROUNDS):
            self.assertEqual(loop(5), [0, -1, 2, -3, 4])

    def test_exception_seen_from_the_loop(self):
        def sees():
            for i in range(3):
                e = sys.exception()
                yield plain(i), type(e)

        def loop():
            try:
                raise KeyError
            except KeyError:
                return [t for i, (x, t) in enumerate(sees())]

        for _ in range(ROUNDS):
            self.assertEqual(loop(), [KeyError] * 3)


class Cleanup(unittest.TestCase):
    def test_closed_when_the_loop_leaves(self):
        def loop(make, log):
            for x in make(guarded(9, log)):
                return x

        for _ in range(ROUNDS):
            for make in (enumerate, itertools.chain, itertools.pairwise):
                log = []
                loop(make, log)
                self.assertEqual(log, ["closed"])

    def test_closed_at_the_end(self):
        def loop(make, log):
            for x in make(guarded(3, log)):
                self.assertEqual(log, [])
            return log

        for _ in range(ROUNDS):
            self.assertEqual(loop(enumerate, []), ["closed"])
            self.assertEqual(loop(lambda g: zip(g, g), []), ["closed"])
            self.assertEqual(loop(lambda g: filter(None, g), []), ["closed"])

    def test_items_die_when_dropped(self):
        live = []

        class Item:
            def __init__(self, v):
                self.v = v
                live.append(v)

            def __del__(self):
                live.remove(self.v)

        def items(n):
            for i in range(n):
                yield Item(plain(i))

        def loop():
            seen = []
            for x in filter(lambda it: it.v % 2, items(6)):
                seen.append((x.v, list(live)))
                del x
            return seen

        for _ in range(ROUNDS):
            self.assertEqual(loop(), [(1, [1]), (3, [3]), (5, [5])])
            self.assertEqual(live, [])


class Frames(unittest.TestCase):
    def test_stack_from_the_body(self):
        def who():
            f = sys._getframe(1)
            names = []
            while f.f_code.co_name != "test_stack_from_the_body":
                names.append((f.f_code.co_name, f.f_lineno > 0))
                f = f.f_back
            return names

        def gen(n):
            for i in range(n):
                yield who()

        def loop(a):
            out = []
            for x in a:
                out.append(x)
            return out

        want = [("gen", True), ("loop", True)]
        for _ in range(ROUNDS):
            self.assertEqual(loop(enumerate(gen(2))), [(0, want), (1, want)])
            self.assertEqual(loop(itertools.chain(gen(2))), [want, want])
            self.assertEqual(
                loop(zip("ab", gen(2))), [("a", want), ("b", want)]
            )

    def test_line_of_the_loop(self):
        def line():
            return sys._getframe(2).f_lineno

        def gen(n):
            for i in range(n):
                yield line()

        def loop():
            first = sys._getframe().f_lineno
            out = []
            for i, x in enumerate(gen(3)):
                out.append(x - first)
            return out

        for _ in range(ROUNDS):
            self.assertEqual(loop(), [2, 2, 2])

    def test_recursion_limit(self):
        def deep(n):
            for i, x in enumerate(deep(n + 1)):
                yield plain(x)

        def loop():
            for x in enumerate(deep(0)):
                return x

        limit = sys.getrecursionlimit()
        try:
            sys.setrecursionlimit(220)
            for _ in range(20):
                self.assertRaises(RecursionError, loop)
        finally:
            sys.setrecursionlimit(limit)

    def test_nested_loops(self):
        def level(n):
            if n:
                for i, x in enumerate(level(n - 1)):
                    yield x + i
            else:
                yield from calls(4)

        def loop(n):
            out = []
            for i, x in enumerate(level(n)):
                out.append(x)
            return out

        for _ in range(ROUNDS // 4):
            for n in range(5):
                self.assertEqual(loop(n), [(n + 1) * i for i in range(4)])

    def test_tracing_in_the_middle(self):
        events = []

        def tracer(frame, event, arg):
            if frame.f_code.co_name == "gen":
                events.append(event)
            return tracer

        def gen(n):
            for i in range(n):
                yield plain(i)

        def loop(at):
            out = []
            for i, x in enumerate(gen(4)):
                out.append(x)
                if i == at:
                    sys.settrace(tracer)
            sys.settrace(None)
            return out

        for _ in range(ROUNDS):
            self.assertEqual(loop(9), [0, 1, 2, 3])
        self.assertEqual(events, [])
        try:
            self.assertEqual(loop(1), [0, 1, 2, 3])
        finally:
            sys.settrace(None)
        self.assertEqual(events.count("call"), 3)

    @unittest.skipUnless(hasattr(signal, "raise_signal"), "needs raise_signal")
    def test_signal_in_the_body(self):
        def gen(n):
            for i in range(n):
                if i == 3:
                    signal.raise_signal(signal.SIGINT)
                yield plain(i)

        def loop(n):
            out = []
            for i, x in enumerate(gen(n)):
                out.append(x)
            return out

        for _ in range(ROUNDS):
            self.assertEqual(loop(3), [0, 1, 2])
        hits = []
        old = signal.signal(signal.SIGINT, lambda *a: hits.append(1))
        try:
            self.assertEqual(loop(6), [0, 1, 2, 3, 4, 5])
        finally:
            signal.signal(signal.SIGINT, old)
        self.assertEqual(hits, [1])
        old = signal.signal(signal.SIGINT, signal.default_int_handler)
        try:
            self.assertRaises(KeyboardInterrupt, loop, 6)
        finally:
            signal.signal(signal.SIGINT, old)


class Consumers(unittest.TestCase):
    def test_generator_over_an_adapter(self):
        def outer(n):
            for i, x in enumerate(calls(n)):
                yield i + x

        def loop(n):
            out = []
            for a, b in zip(outer(n), outer(n)):
                out.append(a + b)
            return out

        for _ in range(ROUNDS):
            self.assertEqual(loop(5), [0, 4, 8, 12, 16])

    def test_comprehensions(self):
        for _ in range(ROUNDS):
            self.assertEqual([x for i, x in enumerate(calls(4))], [0, 1, 2, 3])
            self.assertEqual({a: b for a, b in zip("ab", calls(4))}, {"a": 0, "b": 1})
            self.assertEqual(sum(x for x in itertools.chain(calls(4), calls(3))), 9)
            self.assertEqual(list(x for x in map(str, calls(2))), ["0", "1"])

    def test_first_line_with_send(self):
        # A generator sent a value elsewhere goes on under its adapter.
        def echo():
            got = None
            for i in range(5):
                got = yield plain(i), got

        def loop():
            g = echo()
            out = [next(g), g.send("a")]
            for i, x in enumerate(g):
                out.append(x)
                if i == 0:
                    out.append(g.send("b"))
            return out

        want = [(0, None), (1, "a"), (2, None), (3, "b"), (4, None)]
        for _ in range(ROUNDS):
            self.assertEqual(loop(), want)



class CountsPastTheMachineWord(unittest.TestCase):
    def test_every_source(self):
        def twice(x):
            return x * 2

        def calls(n):
            for i in range(n):
                yield twice(i)

        sources = {
            "generator": calls,
            "chain": lambda n: itertools.chain(calls(n), calls(2)),
            "islice": lambda n: itertools.islice(calls(n), 1, None),
            "map": lambda n: map(twice, calls(n)),
            "filter": lambda n: filter(None, calls(n)),
            "enumerate": lambda n: enumerate(calls(n), 2**63 - 2),
            "zip": lambda n: zip(calls(n), range(n)),
        }

        def pairs(make, start):
            out = []
            for i, x in enumerate(make(7), start):
                out.append((i, x))
            return out

        def whole(make, start):
            out = []
            for t in enumerate(make(7), start):
                out.append(t)
            return out

        for name, make in sources.items():
            items = list(make(7))
            for start in (2**63 - 3, 2**63 - 1, 2**63, 2**64, -(2**63) - 2):
                want = [(start + k, x) for k, x in enumerate(items)]
                for loop in (pairs, whole):
                    with self.subTest(source=name, start=start, loop=loop.__name__):
                        for _ in range(60):
                            self.assertEqual(loop(make, start), want)


if __name__ == "__main__":
    unittest.main()
