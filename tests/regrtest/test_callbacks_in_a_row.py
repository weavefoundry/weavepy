"""Python callbacks that a built-in calls many times in a row (map, filter,
sorted, min, max, reduce, any, all, sum), and what they may do in between."""

import functools
import gc
import sys
import threading
import unittest
import weakref

ROUNDS = 400


def work(x):
    for _ in (1,):
        pass
    return x + 1


def odd(x):
    for _ in (1,):
        pass
    return x % 2


def plus(a, b):
    for _ in (1,):
        pass
    return a + b


class Scale:
    def __init__(self, by):
        self.by = by

    def times(self, x):
        for _ in (1,):
            pass
        return x * self.by


class Results(unittest.TestCase):
    def test_every_taker(self):
        xs = list(range(150))
        ys = [x + 1 for x in xs]
        by3 = Scale(3).times
        for _ in range(20):
            self.assertEqual(list(map(work, xs)), ys)
            self.assertEqual(tuple(map(work, tuple(xs))), tuple(ys))
            self.assertEqual(set(map(work, range(150))), set(ys))
            self.assertEqual(sum(map(work, xs)), sum(ys))
            self.assertEqual(sum(map(work, xs), 0.5), sum(ys) + 0.5)
            self.assertEqual(list(map(by3, xs)), [x * 3 for x in xs])
            self.assertEqual(max(map(work, xs)), 150)
            self.assertEqual(list(filter(odd, xs)), xs[1::2])
            self.assertEqual(sum(filter(odd, xs)), sum(xs[1::2]))
            self.assertEqual(sorted(xs, key=by3, reverse=True), xs[::-1])
            self.assertEqual(max(xs, key=work), 149)
            self.assertEqual(min(iter(xs), key=work), 0)
            self.assertEqual(functools.reduce(plus, xs), sum(xs))
            self.assertEqual(functools.reduce(plus, tuple(xs), 5), sum(xs) + 5)
            self.assertEqual(functools.reduce(plus, iter(xs), 5), sum(xs) + 5)
            self.assertEqual(any(map(odd, xs)), True)
            self.assertEqual(all(map(work, xs)), True)
            self.assertEqual(all(map(odd, xs)), False)
            out = [0]
            out.extend(map(work, xs))
            self.assertEqual(out, [0] + ys)

    def test_any_stops_where_it_is_settled(self):
        for _ in range(60):
            it = iter(range(200))
            self.assertTrue(any(map(odd, it)))
            self.assertEqual(next(it), 2)
            it = iter([1, 1, 2, 3])
            self.assertFalse(all(map(odd, it)))
            self.assertEqual(list(it), [3])

    def test_results_of_mixed_kinds(self):
        def kind(x):
            for _ in (1,):
                pass
            return [x, x + 0.5, 2 ** 70, True][x % 4]

        xs = list(range(40))
        want = [kind(x) for x in xs]
        for _ in range(40):
            self.assertEqual(list(map(kind, xs)), want)
            self.assertEqual(sum(map(kind, xs)), sum(want))
            self.assertEqual(max(xs, key=kind), max((w, -x) for x, w in
                                                    enumerate(want))[1] * -1)
            self.assertEqual(min(xs, key=kind), want.index(min(want)))

    def test_truth_of_any_kind(self):
        class Maybe:
            def __init__(self, x):
                self.x = x

            def __bool__(self):
                return self.x % 3 == 0

        def asks(x):
            for _ in (1,):
                pass
            return Maybe(x) if x % 2 else ["", "a"][x % 4 // 2]

        xs = list(range(60))
        want = [x for x in xs if asks(x)]
        for _ in range(40):
            self.assertEqual(list(filter(asks, xs)), want)
        self.assertEqual(any(map(asks, [1, 5, 4])), False)
        self.assertEqual(any(map(asks, [1, 5, 9])), True)

    def test_keys_that_compare_in_python(self):
        class Key:
            def __init__(self, x):
                self.x = x

            def __lt__(self, other):
                return self.x < other.x

            def __gt__(self, other):
                return self.x > other.x

        def key(x):
            for _ in (1,):
                pass
            return Key(-x)

        for _ in range(30):
            self.assertEqual(max(range(50), key=key), 0)
            self.assertEqual(min(range(50), key=key), 49)
            self.assertEqual(sorted(range(50), key=key), list(range(49, -1, -1)))

    def test_first_of_equals(self):
        def key(x):
            for _ in (1,):
                pass
            return x[0]

        xs = [(1, "a"), (2, "b"), (2, "c"), (1, "d")]
        fl = [(1.0, "a"), (2.0, "b"), (2.0, "c"), (1.0, "d")]
        for _ in range(ROUNDS):
            self.assertEqual(max(xs, key=key)[1], "b")
            self.assertEqual(min(xs, key=key)[1], "a")
            self.assertEqual(max(fl, key=key)[1], "b")
            self.assertEqual(min(iter(fl), key=key)[1], "a")
        nan = float("nan")
        self.assertEqual(max([(nan, 1), (1.0, 2)], key=key)[1], 1)
        self.assertEqual(max([(1.0, 1), (nan, 2)], key=key)[1], 1)

    def test_empty(self):
        for _ in range(ROUNDS):
            self.assertEqual(list(map(work, [])), [])
            self.assertEqual(sum(map(work, [])), 0)
            self.assertEqual(max([], key=work, default=7), 7)
            self.assertEqual(sorted([], key=work), [])
            self.assertEqual(functools.reduce(plus, [], 3), 3)
            self.assertEqual(functools.reduce(plus, [4]), 4)


class Shapes(unittest.TestCase):
    def test_signatures(self):
        def opt(x, k=10):
            for _ in (1,):
                pass
            return x + k

        def star(*a):
            for _ in (1,):
                pass
            return a

        def kw(x, *, k=3, **d):
            for _ in (1,):
                pass
            return (x, k, d)

        def cell(x):
            for _ in (1,):
                pass
            return lambda: x

        def two(x, y):
            return x

        def outer(n):
            def inner(x):
                for _ in (1,):
                    pass
                return x + n
            return inner

        xs = list(range(30))
        for _ in range(40):
            self.assertEqual(list(map(opt, xs)), [x + 10 for x in xs])
            self.assertEqual(list(map(star, xs)), [(x,) for x in xs])
            self.assertEqual(list(map(kw, xs)), [(x, 3, {}) for x in xs])
            self.assertEqual([f() for f in map(cell, xs)], xs)
            self.assertEqual([f() for f in list(map(cell, xs))], xs)
            self.assertEqual(list(map(outer(5), xs)), [x + 5 for x in xs])
            self.assertEqual(list(map(outer(6), xs)), [x + 6 for x in xs])
        with self.assertRaises(TypeError):
            list(map(two, xs))

    def test_generator_functions_and_coroutines(self):
        def gen(x):
            yield x
            yield x + 1

        async def coro(x):
            return x

        for _ in range(40):
            self.assertEqual([list(g) for g in list(map(gen, [1, 2]))],
                             [[1, 2], [2, 3]])
            for c in list(map(coro, [1, 2])):
                c.close()


class InBetween(unittest.TestCase):
    def test_source_that_changes(self):
        def run():
            xs = list(range(10))

            def f(x):
                for _ in (1,):
                    pass
                if x == 3:
                    xs.append(100)
                if x == 5:
                    del xs[8:]
                return x

            return list(map(f, xs))

        for _ in range(ROUNDS):
            self.assertEqual(run(), list(range(8)))

    def test_list_that_a_key_changes(self):
        def key(x):
            for _ in (1,):
                pass
            if x == 2:
                xs.append(9)
            if x == 9 and len(xs) < 6:
                xs.append(11)
            return x

        def first(x):
            for _ in (1,):
                pass
            del xs[1:]
            return x

        for _ in range(100):
            xs = [1, 2, 3]
            self.assertEqual(max(xs, key=key), 11)
            self.assertEqual(xs, [1, 2, 3, 9, 11])
            xs = [3, 9, 1]
            self.assertEqual(max(xs, key=first), 3)

    def test_receiver_that_is_read(self):
        out = []

        def f(x):
            for _ in (1,):
                pass
            return len(out) + x

        for _ in range(ROUNDS):
            del out[:]
            out.extend(map(f, [0, 0, 0, 0]))
            self.assertEqual(out, [0, 1, 2, 3])

    def test_raises(self):
        seen = []

        def f(x):
            seen.append(x)
            if x == 20:
                raise KeyError(x)
            if x == 30:
                raise StopIteration
            return x

        for _ in range(60):
            del seen[:]
            with self.assertRaises(KeyError) as c:
                list(map(f, range(50)))
            self.assertEqual(c.exception.args, (20,))
            self.assertEqual(seen, list(range(21)))
            self.assertEqual(list(map(f, range(25, 50))), list(range(25, 30)))
            self.assertEqual(sum(map(f, range(25, 50))), sum(range(25, 30)))
            self.assertEqual(list(filter(f, range(25, 50))), list(range(25, 30)))
            with self.assertRaises(KeyError):
                sorted(range(50), key=f)
            with self.assertRaises(StopIteration):
                sorted(range(25, 50), key=f)
            with self.assertRaises(KeyError):
                max(range(50), key=f)
            with self.assertRaises(StopIteration):
                functools.reduce(lambda a, b: f(b), range(25, 50))

    def test_traceback(self):
        def f(x):
            for _ in (1,):
                pass
            return 1 // x

        for _ in range(100):
            try:
                list(map(f, [3, 2, 1, 0]))
            except ZeroDivisionError as e:
                names, tb = [], e.__traceback__
                while tb:
                    names.append(tb.tb_frame.f_code.co_name)
                    last, tb = tb, tb.tb_next
                self.assertEqual(names, ["test_traceback", "f"])
                self.assertEqual(last.tb_frame.f_locals["x"], 0)

    def test_within_itself(self):
        def f(x):
            if x <= 0:
                return 0
            return 1 + sum(map(f, [x - 1, x - 2]))

        def plain(x):
            return 0 if x <= 0 else 1 + plain(x - 1) + plain(x - 2)

        for _ in range(8):
            self.assertEqual(f(10), plain(10))

    def test_depth(self):
        def f(x):
            return list(map(f, [x + 1]))

        for _ in range(3):
            with self.assertRaises(RecursionError):
                f(0)

    def test_frames_kept(self):
        frames = []

        def f(x):
            if x % 7 == 3:
                frames.append(sys._getframe())
            return x

        for _ in range(60):
            del frames[:]
            self.assertEqual(list(map(f, range(20))), list(range(20)))
            self.assertEqual([fr.f_locals["x"] for fr in frames], [3, 10, 17])
            self.assertEqual(frames[0].f_back, sys._getframe())

    def test_code_that_is_replaced(self):
        g = {}
        src = ("def b(x):\n for _ in (1,): pass\n return 'b'\n"
               "def a(x):\n for _ in (1,): pass\n"
               " if x == 5: a.__code__ = b.__code__\n return 'a'\n")
        exec(src, g)
        a = g["a"]
        code = a.__code__
        for _ in range(60):
            a.__code__ = code
            self.assertEqual("".join(map(a, range(9))), "aaaaaabbb")
            a.__code__ = code
            self.assertEqual("".join(list(map(a, range(9)))), "aaaaaabbb")

    def test_defaults_that_change(self):
        def f(x, k=1):
            for _ in (1,):
                pass
            if x == 2:
                f.__defaults__ = (k + 1,)
            return k

        for _ in range(60):
            f.__defaults__ = (1,)
            self.assertEqual(list(map(f, range(5))), [1, 1, 1, 2, 2])

    def test_finalizers(self):
        log = []

        class Loud:
            def __init__(self, x):
                self.x = x

            def __del__(self):
                log.append(self.x)
                list(map(work, [1, 2, 3]))

        def f(x):
            held = Loud(x)
            log.append("f%d" % x)
            return x

        want = []
        for x in range(12):
            want += ["f%d" % x, x]
        for _ in range(40):
            del log[:]
            self.assertEqual(list(map(f, range(12))), list(range(12)))
            self.assertEqual(log, want)

    def test_nothing_is_held(self):
        class Thing:
            pass

        def f(x):
            y = x
            return None

        for _ in range(60):
            t = Thing()
            r = weakref.ref(t)
            list(map(f, [t, 1]))
            sorted([t], key=f)
            functools.reduce(lambda a, b: f(b), [1, t, 2])
            max([t, 1], key=lambda x: (f(x), 1)[1])
            del t
            self.assertIsNone(r())

    def test_counts(self):
        x = object()
        xs = [x] * 50

        def f(x):
            for _ in (1,):
                pass
            return None

        def keep(x):
            for _ in (1,):
                pass
            return False

        for _ in range(20):
            before = sys.getrefcount(x)
            list(map(f, xs))
            list(filter(keep, xs))
            any(map(f, xs))
            max(xs, key=keep)
            self.assertEqual(sys.getrefcount(x), before)

    def test_collections(self):
        def f(x):
            a = []
            a.append(a)
            return len(a)

        gc.collect()
        self.assertEqual(sum(map(f, range(20000))), 20000)
        self.assertLess(gc.collect(), 20000)

    def test_tracing(self):
        calls = []

        def tracer(frame, event, arg):
            if frame.f_code.co_name == "traced":
                calls.append(event)
            return tracer

        def traced(x):
            for _ in (1,):
                pass
            if x == 3:
                sys.settrace(tracer)
            return x

        for _ in range(30):
            list(map(work, range(70)))
            list(map(traced, [1, 2]))
        del calls[:]
        try:
            out = list(map(traced, [1, 3, 5, 6]))
        finally:
            sys.settrace(None)
        self.assertEqual(out, [1, 3, 5, 6])
        self.assertEqual(calls.count("call"), 2)
        self.assertEqual(calls.count("return"), 2)

    def test_other_threads_get_a_turn(self):
        ticks = []
        done = threading.Event()

        def other():
            while not done.is_set():
                ticks.append(1)
                done.wait(0.001)

        t = threading.Thread(target=other)
        t.start()
        try:
            for _ in range(200):
                if len(ticks) >= 3:
                    break
                sum(map(work, range(50000)))
                sorted(range(20000), key=work)
        finally:
            done.set()
            t.join()
        self.assertGreaterEqual(len(ticks), 3)


if __name__ == "__main__":
    unittest.main()
