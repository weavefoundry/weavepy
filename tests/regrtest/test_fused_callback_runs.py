"""Python functions that native code calls many times (sort keys, map and
filter functions, reduce steps, comparison methods, groupby keys and
iter(callable, sentinel) functions) behave as ordinary calls do, however
often they have run."""

import functools
import gc
import itertools
import re
import sys
import threading
import unittest
import weakref

ROUNDS = 400
COUNT = 0


def counted(x):
    global COUNT
    COUNT += 1
    return x


def late_error(x):
    global COUNT
    COUNT += 1
    if x == 7:
        raise ValueError(x)
    return x


def tried(x, table={i: i for i in range(5)}):
    try:
        return table[x]
    except KeyError:
        return -x


def warm(f, *arg_lists):
    for _ in range(ROUNDS):
        for args in arg_lists:
            f(*args)


class Tracked:
    pass


class LessThan:
    def __init__(self, v):
        self.v = v

    def __lt__(self, other):
        global COUNT
        COUNT += 1
        if not isinstance(other, LessThan):
            return NotImplemented
        if self.v is None:
            raise ArithmeticError("no order")
        return self.v < other.v


class Equal:
    def __init__(self, v, answer=None):
        self.v = v
        self.answer = answer

    __hash__ = None

    def __eq__(self, other):
        global COUNT
        COUNT += 1
        if self.answer is not None:
            return self.answer
        if other.__class__ is not self.__class__:
            return NotImplemented
        return self.v == other.v


class Truth:
    def __init__(self, value):
        self.value = value

    def __bool__(self):
        if self.value is None:
            raise LookupError("no truth")
        return self.value


class CallbackResults(unittest.TestCase):
    def test_every_item_is_called_once(self):
        global COUNT
        xs = list(range(40))
        drivers = [
            lambda: sorted(xs, key=counted),
            lambda: list(map(counted, xs)),
            lambda: [min(xs, key=counted), max(xs, key=counted)],
            lambda: [k for k, _ in itertools.groupby(xs, counted)],
            lambda: list(itertools.takewhile(lambda x: counted(x) >= 0, xs)),
        ]
        wants = [xs, xs, [0, 39], xs, xs]
        calls = [40, 40, 80, 40, 40]
        for _ in range(ROUNDS // 4):
            for driver, want, n in zip(drivers, wants, calls):
                COUNT = 0
                self.assertEqual(driver(), want)
                self.assertEqual(COUNT, n)

    def test_globals_and_defaults_follow_each_function(self):
        # Two functions over one code object, each with its own globals and
        # defaults.
        source = "def f(x, k=1):\n    global N\n    N = N + k\n    return x + N\n"
        spaces = []
        for start in (0, 1000):
            ns = {"N": start}
            exec(compile(source, "two", "exec"), ns)
            spaces.append(ns)
        a, b = spaces
        twin = type(a["f"])(a["f"].__code__, b, "g", (5,))
        for i in range(ROUNDS):
            self.assertEqual(list(map(a["f"], [0, 0])), [2 * i + 1, 2 * i + 2])
            self.assertEqual(sorted([0], key=twin), [0])
        self.assertEqual(a["N"], 2 * ROUNDS)
        self.assertEqual(b["N"], 1000 + 5 * ROUNDS)

    def test_closures_share_one_code(self):
        def make():
            total = 0

            def add(x):
                nonlocal total
                total += x
                return total
            return add

        for _ in range(ROUNDS):
            one, two = make(), make()
            self.assertEqual(list(map(one, [1, 2, 3])), [1, 3, 6])
            self.assertEqual(list(map(two, [5, 5])), [5, 10])
            self.assertEqual(list(map(one, [1])), [7])

    def test_wrong_argument_counts(self):
        warm(lambda: list(map(counted, [1, 2, 3])), ())
        with self.assertRaisesRegex(TypeError, "takes 1 positional argument"):
            list(map(counted, [1], [2]))
        with self.assertRaisesRegex(TypeError, "missing 1 required"):
            next(iter(counted, 0))

    def test_defaults_replaced(self):
        def f(x, k=1):
            global COUNT
            COUNT += 1
            return x + k
        warm(lambda: list(map(f, [1, 2, 3])), ())
        f.__defaults__ = (10,)
        self.assertEqual(list(map(f, [1, 2])), [11, 12])
        f.__defaults__ = None
        with self.assertRaisesRegex(TypeError, "missing 1 required"):
            list(map(f, [1]))

    def test_code_replaced(self):
        def f(x):
            global COUNT
            COUNT += 1
            return x

        def g(x):
            global COUNT
            COUNT += 1
            return -x
        xs = [1, 2, 3]
        warm(lambda: sorted(xs, key=f), ())
        f.__code__ = g.__code__
        self.assertEqual(sorted(xs, key=f), [3, 2, 1])

    def test_blind_except_clause(self):
        xs = list(range(10))
        want = [0, 1, 2, 3, 4, -5, -6, -7, -8, -9]
        for _ in range(ROUNDS):
            self.assertEqual(list(map(tried, xs)), want)
            self.assertEqual(sorted(xs, key=tried)[0], 9)
        self.assertIsNone(sys.exception())


class CallbackErrors(unittest.TestCase):
    def test_error_leaves_and_the_next_call_runs(self):
        good = [1, 2, 3]
        warm(lambda: list(map(late_error, good)), ())
        drivers = [
            lambda xs: list(map(late_error, xs)),
            lambda xs: sorted(xs, key=late_error),
            lambda xs: max(xs, key=late_error),
            lambda xs: [k for k, g in itertools.groupby(xs, late_error)],
        ]
        for _ in range(60):
            for driver in drivers:
                try:
                    driver([1, 7, 3])
                except ValueError as e:
                    tb = e.__traceback__
                else:
                    self.fail("no error")
                names = []
                while tb is not None:
                    names.append(tb.tb_frame.f_code.co_name)
                    last = tb
                    tb = tb.tb_next
                self.assertEqual(names[-1], "late_error")
                self.assertEqual(last.tb_frame.f_locals, {"x": 7})
                self.assertEqual(
                    last.tb_lineno, late_error.__code__.co_firstlineno + 4)
                driver(good)

    def test_recursion_limit(self):
        def deep(n):
            global COUNT
            COUNT += 1
            return next(map(deep, [n + 1]))
        for _ in range(3):
            with self.assertRaises(RecursionError):
                deep(0)

        def down(n):
            global COUNT
            COUNT += 1
            return max(map(down, [n - 1])) + 1 if n else 0
        for _ in range(ROUNDS):
            self.assertEqual(down(20), 20)

    def test_nested_calls_of_one_function(self):
        def tree(t):
            global COUNT
            COUNT += 1
            if type(t) is int:
                return t
            return functools.reduce(lambda a, b: a + b, map(tree, t), 0)
        t = [1, [2, 3, [4]], [[5]], 6]
        for _ in range(ROUNDS):
            self.assertEqual(tree(t), 21)


class CallbackFrames(unittest.TestCase):
    def test_frames_seen_from_the_callback(self):
        seen = []

        def look(x):
            local = x * 2
            if x % 50 == 0:
                f = sys._getframe()
                seen.append((f.f_code.co_name, dict(f.f_locals),
                             f.f_back.f_code.co_name))
            return local

        def caller():
            return list(map(look, range(1, 101)))

        for _ in range(20):
            del seen[:]
            self.assertEqual(caller(), list(range(2, 201, 2)))
            self.assertEqual([s[0] for s in seen], ["look", "look"])
            self.assertEqual([s[1]["local"] for s in seen], [100, 200])
            self.assertEqual({s[2] for s in seen}, {"caller"})

    def test_kept_frame_keeps_its_locals(self):
        frames = []

        def keep(x):
            y = [x]
            if x in (3, 6):
                frames.append(sys._getframe())
            return y[0]
        for _ in range(100):
            del frames[:]
            self.assertEqual(list(map(keep, range(9))), list(range(9)))
            self.assertEqual([f.f_locals["y"] for f in frames], [[3], [6]])

    def test_locals_die_with_the_call(self):
        refs = []

        def hold(x):
            t = Tracked()
            refs.append(weakref.ref(t))
            u = t
            return u is t
        for _ in range(100):
            del refs[:]
            self.assertEqual(list(map(hold, range(5))), [True] * 5)
            gc.collect(0)
            self.assertEqual([r() for r in refs], [None] * 5)

    def test_arguments_are_released(self):
        def ignore(x):
            global COUNT
            COUNT += 1
            return None
        for _ in range(100):
            t = Tracked()
            r = weakref.ref(t)
            self.assertEqual(list(map(ignore, [t])), [None])
            del t
            gc.collect(0)
            self.assertIsNone(r())

    def test_callbacks_in_threads(self):
        out = {}

        def work(k):
            total = 0
            for i in range(200):
                total += sum(map(lambda x: counted(x) + k, range(10)))
            out[k] = total
        threads = [threading.Thread(target=work, args=(k,)) for k in range(4)]
        for t in threads:
            t.start()
        for t in threads:
            t.join()
        self.assertEqual(out, {k: 200 * (45 + 10 * k) for k in range(4)})

    def test_trace_set_and_reset_inside(self):
        events = []

        def tracer(frame, event, arg):
            if frame.f_code.co_name == "step":
                events.append(event)
            return tracer

        def step(x):
            global COUNT
            COUNT += 1
            return x
        warm(lambda: list(map(step, [1, 2, 3])), ())

        def turn(x):
            old = sys.gettrace()
            sys.settrace(tracer if x == 1 else old)
            try:
                return step(x)
            finally:
                sys.settrace(old)
        self.assertEqual(sorted([3, 1, 2], key=turn), [1, 2, 3])
        self.assertEqual(events.count("call"), 1)
        self.assertEqual(events.count("return"), 1)
        old = sys.gettrace()
        sys.settrace(tracer)
        try:
            del events[:]
            list(map(step, [1, 2]))
        finally:
            sys.settrace(old)
        self.assertEqual(events.count("call"), 2)


class Comparisons(unittest.TestCase):
    def test_sorting_instances(self):
        items = [LessThan(v) for v in (5, 2, 9, 1, 7, 3)]
        for _ in range(ROUNDS):
            self.assertEqual([x.v for x in sorted(items)], [1, 2, 3, 5, 7, 9])
            self.assertEqual(min(items).v, 1)
            self.assertEqual(max(items).v, 9)
        with self.assertRaisesRegex(ArithmeticError, "no order"):
            sorted([LessThan(1), LessThan(None)])
        with self.assertRaisesRegex(TypeError, "'<' not supported"):
            sorted([LessThan(1), Tracked()])
        self.assertEqual([x.v for x in sorted(items)], [1, 2, 3, 5, 7, 9])

    def test_membership(self):
        items = [Equal(v) for v in range(12)]
        for _ in range(ROUNDS):
            self.assertIn(Equal(11), items)
            self.assertNotIn(Equal(12), items)
            self.assertEqual(items.index(Equal(6)), 6)
            self.assertEqual(items.count(Equal(6)), 1)
        # NotImplemented on both sides falls back to identity.
        other = LessThan(3)
        self.assertNotIn(other, items)
        self.assertIn(other, items + [other])

    def test_results_that_are_not_bools(self):
        warm(lambda: Equal(3) in [Equal(1), Equal(2), Equal(3)], ())
        self.assertIn(Equal(0), [Equal(1, Truth(True))])
        self.assertIn(Equal(0, "yes"), [Equal(1, 0), Equal(1, "yes")])
        self.assertNotIn(Equal(0, 0), [Equal(1, "")])
        with self.assertRaisesRegex(LookupError, "no truth"):
            Equal(0, Truth(None)) in [Equal(1, Truth(None))]

    def test_subclass_goes_first(self):
        calls = []

        class Base:
            def __eq__(self, other):
                calls.append("base")
                return False
            __hash__ = None

        class Sub(Base):
            def __eq__(self, other):
                calls.append("sub")
                return True
        for _ in range(ROUNDS):
            self.assertNotIn(Base(), [Base()])
            self.assertIn(Sub(), [Sub()])
            del calls[:]
            self.assertIn(Sub(), [Base()])
            self.assertIn(Base(), [Sub()])
            self.assertEqual(calls, ["sub", "sub"])


class OtherDrivers(unittest.TestCase):
    def test_iter_with_sentinel(self):
        for _ in range(ROUNDS):
            state = [0]

            def step():
                state[0] += 1
                return state[0] % 6
            self.assertEqual(list(iter(step, 0)), [1, 2, 3, 4, 5])
            self.assertEqual(state, [6])

            def stops():
                state[0] += 1
                if state[0] == 9:
                    raise StopIteration
                return state[0]
            it = iter(stops, None)
            self.assertEqual(list(it), [7, 8])
            self.assertEqual(list(it), [])
            self.assertEqual(state, [9])

    def test_groupby(self):
        def key(x):
            global COUNT
            COUNT += 1
            return x // 3
        for _ in range(ROUNDS):
            got = [(k, list(g)) for k, g in itertools.groupby(range(8), key)]
            self.assertEqual(got, [(0, [0, 1, 2]), (1, [3, 4, 5]), (2, [6, 7])])
            self.assertEqual(
                [k for k, _ in itertools.groupby(range(8), key)], [0, 1, 2])

    def test_re_sub(self):
        def up(m):
            global COUNT
            COUNT += 1
            return m.group().upper()
        for _ in range(ROUNDS):
            self.assertEqual(re.sub("[a-c]", up, "abcdef"), "ABCdef")

    def test_cmp_to_key(self):
        def order(a, b):
            global COUNT
            COUNT += 1
            return b - a
        for _ in range(ROUNDS):
            self.assertEqual(
                sorted([3, 1, 2], key=functools.cmp_to_key(order)), [3, 2, 1])


class GlobalStores(unittest.TestCase):
    def test_binding_moves_and_goes(self):
        ns = {"A": 0, "B": 0, "C": 0}
        exec("def f(x):\n    global B, C\n    B = x\n    C = B + 1\n"
             "    return C\n", ns)
        f = ns["f"]
        for i in range(ROUNDS):
            self.assertEqual(f(i), i + 1)
            self.assertEqual((ns["B"], ns["C"]), (i, i + 1))
        del ns["A"]
        self.assertEqual(f(5), 6)
        del ns["B"]
        self.assertEqual(f(6), 7)
        self.assertEqual((ns["B"], ns["C"]), (6, 7))
        for i in range(100):
            ns["pad%d" % i] = i
        del ns["C"], ns["B"]
        self.assertEqual(f(8), 9)
        self.assertEqual((ns["B"], ns["C"]), (8, 9))
        self.assertEqual(ns["pad99"], 99)

    def test_one_code_two_globals(self):
        code = compile("def f(x):\n    global T\n    T = x\n    return T\n",
                       "two", "exec")
        a, b = {"T": 0}, {"p": 1, "q": 2, "T": 0}
        exec(code, a)
        g = type(a["f"])(a["f"].__code__, b)
        for i in range(ROUNDS):
            a["f"](i)
            g(-i)
            self.assertEqual((a["T"], b["T"]), (i, -i))
        self.assertEqual((b["p"], b["q"]), (1, 2))

    def test_displaced_value_is_released(self):
        ns = {"H": None}
        exec("def f(x):\n    global H\n    H = x\n", ns)
        f = ns["f"]
        gone = []

        class Loud:
            def __init__(self, n):
                self.n = n

            def __del__(self):
                gone.append(self.n)
        for i in range(ROUNDS):
            f(i)
        for i in range(5):
            f(Loud(i))
        f(None)
        gc.collect(0)
        self.assertEqual(gone, [0, 1, 2, 3, 4])


if __name__ == "__main__":
    unittest.main()
