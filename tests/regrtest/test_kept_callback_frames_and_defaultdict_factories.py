"""Callbacks that native drivers call item after item (map, filter, sorted,
min, max, functools.reduce, the itertools adapters): each call is its own
activation, whatever the driver keeps between calls. And d[key] of a
defaultdict whose factory runs code, with dict.__getitem__ reaching
__missing__ however it is called."""

import bisect
import collections
import functools
import gc
import heapq
import itertools
import operator
import sys
import threading
import types
import unittest
import weakref

ROUNDS = 400


def bump(x):
    while x > 30:
        x -= 7
    return x


def triple(x):
    t = 0
    for d in (1, 2, 3):
        t += x * d
    return t


def swapped(v):
    return bump(v) - 1000


def swapper(v):
    if v == 3:
        swapper.__code__ = swapped.__code__
    return bump(v) + 1


class CallbackResults(unittest.TestCase):
    def test_map_filter_reduce(self):
        xs = list(range(1, 41))
        f = lambda v: bump(v) + 1
        g = lambda v: triple(v) % 3
        r = lambda a, b: a + bump(b)
        want_map = [bump(v) + 1 for v in xs]
        want_filter = [v for v in xs if triple(v) % 3]
        want_reduce = xs[0] + sum(bump(v) for v in xs[1:])
        for _ in range(ROUNDS):
            got_map = list(map(f, xs))
            got_filter = list(filter(g, xs))
            got_reduce = functools.reduce(r, xs)
        self.assertEqual(got_map, want_map)
        self.assertEqual(got_filter, want_filter)
        self.assertEqual(got_reduce, want_reduce)

    def test_keys(self):
        xs = [(i * 37) % 101 for i in range(40)]
        k = lambda v: -bump(v)
        want_sorted = sorted(xs, key=lambda v: -bump(v))
        for _ in range(ROUNDS):
            a = sorted(xs, key=k)
            b = max(xs, key=k)
            c = min(xs, key=k)
        self.assertEqual(a, want_sorted)
        self.assertEqual(b, max(xs, key=lambda v: -bump(v)))
        self.assertEqual(c, min(xs, key=lambda v: -bump(v)))

    def test_nested_adapters(self):
        xs = list(range(30))
        f = lambda v: bump(v) + 1
        g = lambda v: triple(v) - 1
        h = lambda v: bump(v) * 2
        want = [bump(triple(v) - 1) + 1 for v in xs]
        want3 = [bump(bump(triple(v) - 1) + 1) * 2 for v in xs]
        for _ in range(ROUNDS):
            got = list(map(f, map(g, xs)))
            got3 = list(map(h, map(f, map(g, xs))))
        self.assertEqual(got, want)
        self.assertEqual(got3, want3)

    def test_callback_that_drives_itself(self):
        def walk(node):
            if isinstance(node, int):
                return bump(node)
            return sum(map(walk, node))

        tree = [1, [2, 3, [40, 50]], [[60], 7], 80]
        want = bump(1) + bump(2) + bump(3) + bump(40) + bump(50) + bump(60) + bump(7) + bump(80)
        for _ in range(ROUNDS):
            got = walk(tree)
        self.assertEqual(got, want)

    def test_bound_method_callback(self):
        class Acc:
            def __init__(self):
                self.seen = []

            def take(self, v):
                self.seen.append(bump(v))
                return len(self.seen)

        acc = Acc()
        for _ in range(ROUNDS):
            acc.seen = []
            got = list(map(acc.take, range(25, 45)))
        self.assertEqual(got, list(range(1, 21)))
        self.assertEqual(acc.seen, [bump(v) for v in range(25, 45)])

    def test_closures_of_one_code(self):
        def make(k):
            return lambda v: bump(v) + k

        fs = [make(k) for k in range(6)]
        for _ in range(ROUNDS):
            got = [list(map(f, (5, 35, 65))) for f in fs]
        self.assertEqual(got, [[bump(5) + k, bump(35) + k, bump(65) + k] for k in range(6)])

    def test_one_code_under_two_globals(self):
        src = "def scaled(v):\n    return bump(v) * SCALE\n"
        ga = {"bump": bump, "SCALE": 2}
        exec(src, ga)
        fa = ga["scaled"]
        gb = {"bump": lambda v: v + 100, "SCALE": 3}
        fb = types.FunctionType(fa.__code__, gb, "scaled")
        for _ in range(ROUNDS):
            a = list(map(fa, (1, 40)))
            b = list(map(fb, (1, 40)))
        self.assertEqual(a, [2, bump(40) * 2])
        self.assertEqual(b, [303, 420])


class CallbackActivations(unittest.TestCase):
    def test_raise_then_carry_on(self):
        def f(v):
            if v == 13:
                raise ValueError(v)
            return bump(v) + 1

        good = list(range(12))
        bad = list(range(20))
        for _ in range(ROUNDS):
            a = list(map(f, good))
            with self.assertRaises(ValueError) as cm:
                list(map(f, bad))
            b = list(map(f, good))
        self.assertEqual(cm.exception.args, (13,))
        self.assertEqual(a, b)
        self.assertEqual(a, [bump(v) + 1 for v in good])

    def test_traceback_keeps_the_failing_locals(self):
        def f(v):
            local = v * 2
            if v == 5:
                raise KeyError(local)
            return bump(local)

        for _ in range(ROUNDS):
            try:
                list(map(f, range(10)))
            except KeyError as e:
                tb = e.__traceback__
        while tb.tb_next is not None:
            tb = tb.tb_next
        self.assertEqual(tb.tb_frame.f_code.co_name, "f")
        self.assertEqual(tb.tb_frame.f_locals["v"], 5)
        self.assertEqual(tb.tb_frame.f_locals["local"], 10)
        # Later calls run in activations of their own.
        self.assertEqual(list(map(f, (1, 2))), [bump(2), bump(4)])
        self.assertEqual(tb.tb_frame.f_locals["v"], 5)

    def test_captured_frames_stay_apart(self):
        frames = []

        def f(v):
            mine = v + 1000
            if v % 7 == 0:
                frames.append(sys._getframe())
            return bump(v)

        for _ in range(50):
            frames.clear()
            got = list(map(f, range(22)))
        self.assertEqual(got, [bump(v) for v in range(22)])
        self.assertEqual([fr.f_locals["v"] for fr in frames], [0, 7, 14, 21])
        self.assertEqual([fr.f_locals["mine"] for fr in frames], [1000, 1007, 1014, 1021])
        self.assertEqual(len({id(fr) for fr in frames}), 4)
        for fr in frames:
            self.assertIs(fr.f_back.f_code, CallbackActivations.test_captured_frames_stay_apart.__code__)

    def test_locals_die_at_each_return(self):
        log = []

        class Res:
            def __init__(self, n):
                self.n = n

            def __del__(self):
                log.append(("del", self.n))

        def f(v):
            r = Res(v)
            log.append(("in", v))
            return bump(v + r.n)

        for _ in range(60):
            log.clear()
            got = list(map(f, (1, 2, 3)))
        self.assertEqual(got, [2, 4, 6])
        self.assertEqual(
            log,
            [("in", 1), ("del", 1), ("in", 2), ("del", 2), ("in", 3), ("del", 3)],
        )

    def test_arguments_die_with_their_call(self):
        class Item:
            pass

        def f(item):
            return bump(len(type(item).__name__))

        for _ in range(ROUNDS):
            got = list(map(f, (Item() for _ in range(3))))
        self.assertEqual(got, [4, 4, 4])
        item = Item()
        ref = weakref.ref(item)
        self.assertEqual(list(map(f, [item])), [4])
        del item
        gc.collect()
        self.assertIsNone(ref())

    def test_function_dies_after_its_drain(self):
        def make():
            payload = []

            def f(v):
                payload.append(v)
                return bump(v)

            return f, weakref.ref(f)

        for _ in range(60):
            f, ref = make()
            self.assertEqual(list(map(f, (1, 2, 3))), [1, 2, 3])
            del f
            gc.collect()
            self.assertIsNone(ref())

    def test_code_swapped_between_items(self):
        original = swapper.__code__
        try:
            for _ in range(60):
                swapper.__code__ = original
                got = list(map(swapper, range(6)))
        finally:
            swapper.__code__ = original
        self.assertEqual(got, [1, 2, 3, 4, -996, -995])

    def test_unbound_local_each_call(self):
        def f(v):
            if v % 2:
                seen = v
            try:
                return bump(seen)
            except UnboundLocalError:
                return -1

        for _ in range(ROUNDS):
            got = list(map(f, range(6)))
        self.assertEqual(got, [-1, 1, -1, 3, -1, 5])

    def test_trace_set_inside_a_callback(self):
        events = []

        def tracer(frame, event, arg):
            if event == "call" and frame.f_code.co_name == "f":
                events.append(frame.f_locals["v"])
            return None

        def f(v):
            if v == 2:
                sys.settrace(tracer)
            return bump(v)

        old = sys.gettrace()
        try:
            for _ in range(ROUNDS):
                list(map(f, (0, 1)))
            got = list(map(f, range(5)))
        finally:
            sys.settrace(old)
        self.assertEqual(got, [0, 1, 2, 3, 4])
        self.assertEqual(events, [3, 4])

    def test_recursion_limit_in_a_callback(self):
        def deep(v):
            return deep(v + 1) if v >= 0 else 0

        def f(v):
            if v == 2:
                try:
                    return deep(0)
                except RecursionError:
                    return -1
            return bump(v)

        for _ in range(8):
            got = list(map(f, range(4)))
        self.assertEqual(got, [0, 1, -1, 3])

    def test_generator_and_default_callbacks(self):
        def gen(v):
            yield bump(v)

        def dflt(v, k=3):
            return bump(v) + k

        def star(*vs):
            return bump(vs[0])

        for _ in range(ROUNDS):
            a = [next(g) for g in map(gen, (1, 40))]
            b = list(map(dflt, (1, 40)))
            c = list(map(star, (1, 40)))
        self.assertEqual(a, [1, bump(40)])
        self.assertEqual(b, [4, bump(40) + 3])
        self.assertEqual(c, [1, bump(40)])

    def test_other_argument_counts_after_a_kept_call(self):
        def none():
            return bump(41)

        def one(a):
            return bump(a)

        def two(a, b=5):
            return bump(a) + b

        for r in range(ROUNDS):
            self.assertEqual(none(), 27)
            self.assertEqual(list(map(one, [40, 41])), [26, 27])
            self.assertEqual(functools.reduce(two, [40, 41, 42], 0), 67)
            self.assertEqual(list(map(two, [40])), [31])
            if r % 50 == 49:
                for fn, args in ((none, (1,)), (one, ()), (one, (1, 2)), (two, ()), (two, (1, 2, 3))):
                    with self.assertRaises(TypeError):
                        fn(*args)
                with self.assertRaises(TypeError):
                    list(map(none, [1]))
                with self.assertRaises(TypeError):
                    list(map(one, [1], [2]))
                with self.assertRaises(TypeError):
                    max([1, 2], key=none)
                with self.assertRaises(TypeError):
                    functools.reduce(one, [1, 2])

    def test_trace_sees_a_comparison_method(self):
        class Val:
            def __init__(self, v):
                self.v = v

            def __eq__(self, o):
                return self.v == o

            def __lt__(self, o):
                return self.v < o.v

            __hash__ = None

        v, w = Val(1), Val(2)

        def cmp():
            return v == 1

        def least():
            return min(w, v).v

        for _ in range(ROUNDS):
            cmp()
            least()
        calls = []

        def tracer(frame, event, arg):
            if event == "call":
                calls.append(frame.f_code.co_name)
            return None

        sys.settrace(tracer)
        try:
            r = cmp()
            m = least()
        finally:
            sys.settrace(None)
        self.assertTrue(r)
        self.assertEqual(m, 1)
        self.assertEqual(calls, ["cmp", "__eq__", "least", "__lt__"])

    def test_two_threads_one_callback(self):
        f = lambda v: bump(v) + 1
        xs = list(range(50))
        want = [bump(v) + 1 for v in xs]
        out = {}

        def work(name):
            ok = True
            for _ in range(150):
                ok = ok and list(map(f, xs)) == want and sorted(xs, key=f) == sorted(xs, key=lambda v: bump(v) + 1)
            out[name] = ok

        ts = [threading.Thread(target=work, args=(i,)) for i in range(3)]
        for t in ts:
            t.start()
        for t in ts:
            t.join()
        self.assertEqual(out, {0: True, 1: True, 2: True})


class Slot:
    def __init__(self):
        self.items = []
        self.n = 0


def fresh_list():
    return [bump(40)]


class Loud(collections.defaultdict):
    def __missing__(self, key):
        self[key] = value = ("loud", key)
        return value


class Shouting(collections.defaultdict):
    def __getitem__(self, key):
        return ("shout", collections.defaultdict.__getitem__(self, key))


class AdapterCallbacks(unittest.TestCase):
    """itertools adapters whose callbacks run code."""

    def test_predicates(self):
        under = lambda v: bump(v) < 20
        for _ in range(ROUNDS):
            xs = list(range(1, 41))
            self.assertEqual(list(itertools.takewhile(under, xs)), list(range(1, 20)))
            self.assertEqual(list(itertools.dropwhile(under, xs))[:3], [20, 21, 22])
            self.assertEqual(len(list(itertools.filterfalse(under, xs))), 21)
            self.assertEqual(len(list(filter(under, xs))), 19)

    def test_accumulate_starmap_groupby(self):
        add = lambda a, b: a + bump(b)
        for _ in range(ROUNDS):
            xs = list(range(28, 36))
            self.assertEqual(
                list(itertools.accumulate(xs, add)), [28, 57, 87, 111, 136, 162, 189, 217]
            )
            self.assertEqual(
                list(itertools.starmap(add, zip(xs, xs))), [56, 58, 60, 55, 57, 59, 61, 63]
            )
            groups = [(k, list(g)) for k, g in itertools.groupby(xs, key=lambda v: bump(v) > 27)]
            self.assertEqual(groups, [(True, [28, 29, 30]), (False, [31, 32, 33, 34]), (True, [35])])

    def test_predicate_that_raises_midway(self):
        def picky(v):
            if v == 5:
                raise ValueError(v)
            return bump(v) < 100

        for _ in range(ROUNDS // 4):
            it = itertools.takewhile(picky, range(10))
            got = []
            with self.assertRaises(ValueError):
                for v in it:
                    got.append(v)
            self.assertEqual(got, [0, 1, 2, 3, 4])
            self.assertEqual(next(it), 6)

    def test_source_exhausted_under_a_predicate(self):
        under = lambda v: bump(v) < 1000
        for _ in range(ROUNDS // 4):
            src = iter([1, 2, 3])
            it = itertools.takewhile(under, src)
            self.assertEqual(list(it), [1, 2, 3])
            self.assertEqual(list(it), [])
            self.assertEqual(list(src), [])

    def test_bisect_and_heapq_keys(self):
        key = lambda v: bump(v) * 2
        xs = [1, 5, 9, 14, 20, 26]
        for _ in range(ROUNDS):
            self.assertEqual(bisect.bisect_left(xs, 18, key=key), 2)
            self.assertEqual(bisect.bisect_right(xs, 28, key=key), 4)
            self.assertEqual(heapq.nsmallest(2, xs, key=key), [1, 5])
            self.assertEqual(heapq.nlargest(2, xs, key=key), [26, 20])


class DefaultdictFactories(unittest.TestCase):
    """d[key] of a defaultdict whose factory runs code."""

    def test_lambda_function_class_and_partial(self):
        for r in range(ROUNDS):
            a = collections.defaultdict(lambda: 0)
            b = collections.defaultdict(lambda: [])
            c = collections.defaultdict(fresh_list)
            d = collections.defaultdict(Slot)
            e = collections.defaultdict(functools.partial(dict, kind="x"))
            for k in ("p", "q", "p", "r"):
                a[k] += 1
                b[k].append(r)
                c[k].append(k)
                d[k].n += 1
                e[k][k] = r
            self.assertEqual(dict(a), {"p": 2, "q": 1, "r": 1})
            self.assertEqual(dict(b), {"p": [r, r], "q": [r], "r": [r]})
            self.assertEqual(c["p"], [26, "p", "p"])
            self.assertEqual([d[k].n for k in "pqr"], [2, 1, 1])
            self.assertIsNot(d["p"].items, d["q"].items)
            self.assertEqual(e["q"], {"kind": "x", "q": r})
            self.assertEqual(list(a), ["p", "q", "r"])

    def test_nested(self):
        for r in range(ROUNDS):
            tree = collections.defaultdict(lambda: collections.defaultdict(int))
            for a, b in (("x", 1), ("y", 2), ("x", 1), ("x", 3)):
                tree[a][b] += 1
            self.assertEqual({k: dict(v) for k, v in tree.items()}, {"x": {1: 2, 3: 1}, "y": {2: 1}})

    def test_keys_of_many_kinds(self):
        for r in range(ROUNDS // 2):
            d = collections.defaultdict(lambda: [])
            keys = ["s", 7, (1, "a"), 2.5, None, frozenset([1]), b"b", True, -3]
            for k in keys:
                d[k].append(k)
            self.assertEqual(len(d), len(keys))
            self.assertEqual(d[(1, "a")], [(1, "a")])
            self.assertEqual(d[1], [True])
            with self.assertRaises(TypeError):
                d[[1]]
            self.assertEqual(len(d), len(keys) + 0)

    def test_factory_that_raises(self):
        calls = []

        def picky():
            calls.append(len(calls))
            if len(calls) % 2:
                raise LookupError("odd")
            return [len(calls)]

        d = collections.defaultdict(picky)
        for r in range(ROUNDS):
            with self.assertRaises(LookupError) as caught:
                d[r]
            self.assertEqual(caught.exception.args, ("odd",))
            self.assertNotIn(r, d)
            self.assertEqual(d[r], [2 * r + 2])
        self.assertEqual(len(d), ROUNDS)

    def test_factory_that_fills_the_key(self):
        for r in range(ROUNDS // 2):
            d = collections.defaultdict()

            def fill():
                d["k"] = ["first"]
                return ["second"]

            d.default_factory = fill
            got = d["k"]
            self.assertEqual(got, ["first"])
            self.assertIs(got, d["k"])

    def test_factory_that_changes_the_dict(self):
        for r in range(ROUNDS // 4):
            d = collections.defaultdict()

            def grow():
                for i in range(40):
                    d[("pad", len(d), i)] = i
                return len(d)

            d.default_factory = grow
            self.assertEqual(d["a"], 40)
            self.assertEqual(d["b"], 81)
            self.assertEqual(len(d), 82)

            def shrink():
                d.clear()
                return "left"

            d.default_factory = shrink
            self.assertEqual(d["c"], "left")
            self.assertEqual(dict(d), {"c": "left"})

    def test_factory_that_reads_other_keys(self):
        def fib_of(memo):
            def make():
                n = make.n
                return n if n < 2 else ask(n - 1) + ask(n - 2)

            def ask(n):
                make.n = n
                return memo[n]

            memo.default_factory = make
            return ask

        for r in range(ROUNDS // 8):
            memo = collections.defaultdict()
            ask = fib_of(memo)
            self.assertEqual(ask(30), 832040)
            self.assertEqual(len(memo), 31)

    def test_factory_swapped_and_removed(self):
        d = collections.defaultdict(lambda: "a")
        for r in range(ROUNDS):
            self.assertEqual(d[r, 0], "a")
            d.default_factory = list
            self.assertEqual(d[r, 1], [])
            d.default_factory = lambda: "b"
            self.assertEqual(d[r, 2], "b")
            d.default_factory = None
            with self.assertRaises(KeyError) as caught:
                d[r, 3]
            self.assertEqual(caught.exception.args, ((r, 3),))
            d.default_factory = lambda: "a"
        self.assertEqual(len(d), 3 * ROUNDS)

    def test_subclass_hooks_keep_their_say(self):
        for r in range(ROUNDS // 2):
            loud = Loud(lambda: "quiet")
            self.assertEqual(loud["k"], ("loud", "k"))
            self.assertEqual(loud["k"], ("loud", "k"))
            shout = Shouting(lambda: [])
            self.assertEqual(shout["k"], ("shout", []))
            self.assertEqual(dict(shout), {"k": []})

    def test_unbound_and_super_getitem_reach_missing(self):
        class Marked(dict):
            def __missing__(self, key):
                return ("missing", key)

        class Wrapped(dict):
            seen = 0

            def __missing__(self, key):
                Wrapped.seen += 1
                raise KeyError(("gone", key))

            def __getitem__(self, key):
                return ("got", super().__getitem__(key))

        for r in range(ROUNDS // 4):
            m = Marked(a=1)
            self.assertEqual(dict.__getitem__(m, "a"), 1)
            self.assertEqual(dict.__getitem__(m, "b"), ("missing", "b"))
            self.assertEqual(m.__getitem__("c"), ("missing", "c"))
            self.assertEqual(operator.getitem(m, "d"), ("missing", "d"))
            self.assertEqual(len(m), 1)
            d = collections.defaultdict(list)
            self.assertEqual(dict.__getitem__(d, "k"), [])
            self.assertEqual(super(collections.defaultdict, d).__getitem__("j"), [])
            self.assertEqual(sorted(d), ["j", "k"])
            w = Wrapped(a=1)
            self.assertEqual(w["a"], ("got", 1))
            before = Wrapped.seen
            with self.assertRaises(KeyError) as caught:
                w["b"]
            self.assertEqual(caught.exception.args, (("gone", "b"),))
            self.assertEqual(Wrapped.seen, before + 1)
            with self.assertRaises(KeyError) as caught:
                dict.__getitem__({}, "x")
            self.assertEqual(caught.exception.args, ("x",))
            with self.assertRaises(TypeError):
                dict.__getitem__([], 0)

    def test_factory_sees_its_caller(self):
        def where():
            frame = sys._getframe(1)
            return (frame.f_code.co_name, frame.f_lineno)

        def reader(d, k):
            pad = k
            return d[k], pad

        line = reader.__code__.co_firstlineno + 2
        for r in range(ROUNDS // 2):
            d = collections.defaultdict(where)
            self.assertEqual(reader(d, r), (("reader", line), r))

    def test_traceback_names_the_factory(self):
        def boom():
            raise RuntimeError("boom")

        def reader(d, k):
            return d[k]

        d = collections.defaultdict(boom)
        for r in range(ROUNDS // 4):
            try:
                reader(d, r)
            except RuntimeError as e:
                names = []
                tb = e.__traceback__
                while tb is not None:
                    names.append(tb.tb_frame.f_code.co_name)
                    tb = tb.tb_next
                self.assertEqual(names[-2:], ["reader", "boom"])
            else:
                self.fail("no error")

    def test_values_die_on_time(self):
        class Tracked:
            live = 0

            def __init__(self):
                Tracked.live += 1

            def __del__(self):
                Tracked.live -= 1

        for r in range(ROUNDS // 4):
            d = collections.defaultdict(Tracked)
            for k in range(5):
                d[k]
            self.assertEqual(Tracked.live, 5)
            del d[0]
            self.assertEqual(Tracked.live, 4)
            d.clear()
            self.assertEqual(Tracked.live, 0)

    def test_recursive_factory_hits_the_limit(self):
        d = collections.defaultdict()
        d.default_factory = lambda: d["same"]
        for r in range(3):
            with self.assertRaises(RecursionError):
                d["same"]
            self.assertEqual(len(d), 0)

    def test_get_and_membership_leave_it_alone(self):
        for r in range(ROUNDS // 2):
            d = collections.defaultdict(lambda: [bump(50)])
            self.assertIsNone(d.get("k"))
            self.assertNotIn("k", d)
            self.assertEqual(d.setdefault("k", 1), 1)
            self.assertEqual(d["k"], 1)
            self.assertEqual(d["m"], [29])
            self.assertEqual(len(d), 2)


if __name__ == "__main__":
    unittest.main()
