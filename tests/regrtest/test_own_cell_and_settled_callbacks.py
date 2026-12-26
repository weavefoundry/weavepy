"""Callbacks from map, filter, sorted, min and max: functions with cell
variables of their own, plain expressions settled once for a run of items,
and items one of them can't take."""

import functools
import sys
import unittest


class Item:
    prefix = "it"

    def __init__(self, n):
        self.n = n
        self.name = "Item%d" % n

    def label(self, x):
        return x.startswith(self.prefix)


class OwnCells(unittest.TestCase):
    def test_values_when_hot(self):
        def uses(x):
            return sum(x * y for y in (1, 2, 3))

        def has(x):
            return any(c == x for c in (1, 3, 5))

        for _ in range(100):
            self.assertEqual(list(map(uses, range(6))), [0, 6, 12, 18, 24, 30])
            self.assertEqual(list(filter(has, range(6))), [1, 3, 5])
            self.assertEqual(
                sorted(range(4), key=lambda x: -sum(x for _ in "ab")),
                [3, 2, 1, 0],
            )
            self.assertEqual(max(range(5), key=lambda x: [x for _ in (1,)][0]), 4)

    def test_cells_are_fresh_and_escape(self):
        def make(x):
            def get():
                return x

            def put(v):
                nonlocal x
                x = v

            return get, put

        for _ in range(60):
            pairs = list(map(make, range(8)))
            self.assertEqual([g() for g, _ in pairs], list(range(8)))
            pairs[3][1]("new")
            self.assertEqual(
                [g() for g, _ in pairs], [0, 1, 2, "new", 4, 5, 6, 7]
            )

    def test_generators_escape(self):
        def gen(x):
            return (x + y for y in range(3))

        for _ in range(60):
            gens = list(map(gen, range(5)))
            self.assertEqual(
                [list(g) for g in gens],
                [[i, i + 1, i + 2] for i in range(5)],
            )

    def test_unset_and_deleted_cells(self):
        def late(x):
            f = lambda: y
            if x == 7:
                return f()
            y = x
            return f()

        def gone(x):
            f = lambda: x
            if f() == 7:
                del x
            return f()

        for f in (late, gone):
            for _ in range(60):
                self.assertEqual(list(map(f, range(6))), list(range(6)))
                with self.assertRaises(NameError):
                    list(map(f, range(9)))

    def test_comprehensions_swap_a_cell(self):
        # The comprehension's variable has a cell of its own, in the place
        # of the function's of that name, while it runs.
        def shadow(i):
            x = [i]
            out = [lambda: x for x in (i, [i, 2])]
            return x, [g() for g in out]

        def argument(x):
            out = [lambda: x for x in ("a" * 3, [x])]
            return x, [g() for g in out]

        def outer_too(x):
            keep = lambda: x
            out = [lambda: x for x in (1, 2)]
            return keep(), x, out[0](), sys._getframe().f_locals["x"]

        def raises(x):
            keep = lambda: x
            try:
                [(lambda: x, 1 // x) for x in (1, 0)]
            except ZeroDivisionError as e:
                return keep(), x, e.__traceback__.tb_frame.f_locals["x"]

        for _ in range(60):
            self.assertEqual(
                list(map(shadow, range(9))),
                [([i], [[i, 2], [i, 2]]) for i in range(9)],
            )
            self.assertEqual(
                list(map(argument, range(9))),
                [(i, [[i], [i]]) for i in range(9)],
            )
            self.assertEqual(
                list(map(outer_too, range(9))), [(i, i, 2, i) for i in range(9)]
            )
            self.assertEqual(
                list(map(raises, range(9))), [(i, i, i) for i in range(9)]
            )
            self.assertEqual(
                sorted(range(5), key=lambda x: [lambda: x for x in (-x,)][0]()),
                [4, 3, 2, 1, 0],
            )

    def test_exceptions_keep_their_frames(self):
        def bad(x):
            k = x
            get = lambda: k
            if x == 4:
                raise ValueError(get())
            return get()

        for _ in range(80):
            try:
                list(map(bad, range(6)))
            except ValueError as e:
                self.assertEqual(e.args, (4,))
                tb = e.__traceback__.tb_next
                self.assertIs(tb.tb_frame.f_code, bad.__code__)
                self.assertEqual(tb.tb_frame.f_locals["k"], 4)
                self.assertEqual(tb.tb_frame.f_locals["get"](), 4)
            else:
                self.fail("no error")

    def test_frames_and_locals(self):
        seen = []

        def look(x):
            y = x + 1
            get = lambda: y
            seen.append(sys._getframe())
            loc = locals()
            return loc["x"], loc["y"], get()

        for _ in range(60):
            del seen[:]
            self.assertEqual(
                list(map(look, range(4))), [(i, i + 1, i + 1) for i in range(4)]
            )
            self.assertEqual([f.f_locals["y"] for f in seen], [1, 2, 3, 4])

    def test_recursion(self):
        def depth(x):
            get = lambda: x
            if x <= 0:
                return 0
            return 1 + max(map(depth, [get() - 1, get() - 2]))

        for _ in range(20):
            self.assertEqual(list(map(depth, range(7))), list(range(7)))

    def test_comparison_methods(self):
        class Key:
            def __init__(self, v):
                self.v = v

            def __lt__(self, other):
                return any(self.v < o for o in (other.v,))

        for _ in range(40):
            xs = [Key(i * 7 % 11) for i in range(11)]
            self.assertEqual([k.v for k in sorted(xs)], list(range(11)))

    def test_reduce(self):
        def add(a, b):
            return sum(v for v in (a, b, 0) if v is not a) + a

        for _ in range(60):
            self.assertEqual(functools.reduce(add, range(1000, 1010)), 10045)


class Settled(unittest.TestCase):
    def test_one_site_many_receivers(self):
        f = lambda s: s.count("a")
        xs = ["banana", ["a", "b", "a"], ("a",), "", ["x"]] * 4
        want = [3, 2, 1, 0, 0] * 4
        for _ in range(100):
            self.assertEqual(list(map(f, xs)), want)
            self.assertEqual(list(filter(f, xs)), [x for x in xs if "a" in x])
        self.assertEqual(sorted(xs, key=f), [x for w in range(4) for x in xs
                                             if x.count("a") == w])

    def test_methods_shadowed_by_instances(self):
        class S(str):
            def lower(self):
                return "mine"

        f = lambda s: s.lower()
        xs = ["AB", S("AB"), "\xc9T\xc9", ""] * 5
        for _ in range(100):
            self.assertEqual(list(map(f, xs)), ["ab", "mine", "\xe9t\xe9", ""] * 5)

    def test_items_it_declines(self):
        f = lambda x: x + 1
        big = 2 ** 63 - 1
        xs = [1, 2.5, big, True, 3 + 1j, 5] * 3
        for _ in range(100):
            self.assertEqual(list(map(f, xs)), [2, 3.5, big + 1, 2, 4 + 1j, 6] * 3)
        for _ in range(100):
            with self.assertRaises(TypeError):
                list(map(f, [1, 2, "x", 3]))
        got = []
        it = map(f, [1, 2, "x", 3])
        with self.assertRaises(TypeError):
            got.extend(it)
        self.assertEqual(got, [2, 3])
        self.assertEqual(list(it), [4])

    def test_the_list_changes(self):
        class Grow:
            def __init__(self, xs):
                self.xs = xs

            def __add__(self, other):
                self.xs.append(10)
                return 0

        f = lambda x: x + 1
        for _ in range(60):
            list(map(f, range(20)))
        xs = [1, 2]
        xs.append(Grow(xs))
        self.assertEqual(list(map(f, xs)), [2, 3, 0, 11])

    def test_class_values_change(self):
        keep = lambda i: i.name.startswith(i.prefix)
        xs = [Item(i) for i in range(12)]
        for _ in range(100):
            self.assertEqual(list(filter(keep, xs)), [])
        Item.prefix = "Item1"
        try:
            for _ in range(50):
                self.assertEqual([i.n for i in filter(keep, xs)], [1, 10, 11])
            xs[0].prefix = "Item0"
            for _ in range(50):
                self.assertEqual([i.n for i in filter(keep, xs)], [0, 1, 10, 11])
            del xs[0].prefix
            xs[2].__dict__["prefix"] = ""
            for _ in range(50):
                self.assertEqual([i.n for i in filter(keep, xs)], [1, 2, 10, 11])
        finally:
            Item.prefix = "it"
        self.assertEqual([i.n for i in filter(keep, xs)], [2])

    def test_prefix_in_a_method(self):
        it = Item(1)
        words = ["item", "other", "it", "", "\xe9it"] * 4
        for _ in range(100):
            self.assertEqual([w for w in words if it.label(w)], ["item", "it"] * 4)
        it.prefix = "ot"
        self.assertEqual([w for w in words if it.label(w)], ["other"] * 4)
        it.prefix = ("ot", "it")
        self.assertEqual(
            [w for w in words if it.label(w)], ["item", "other", "it"] * 4
        )
        it.prefix = 1
        with self.assertRaises(TypeError):
            it.label("x")

    def test_parts(self):
        class Slotted:
            __slots__ = ("n",)

            def __init__(self, n):
                self.n = n

        class Prop:
            def __init__(self, n):
                self._n = n

            @property
            def n(self):
                return self._n

        f = lambda p: p.n
        xs = [c(i) for i in range(5) for c in (Item, Slotted, Prop)]
        want = [i for i in range(5) for _ in range(3)]
        for _ in range(100):
            self.assertEqual(list(map(f, xs)), want)
            self.assertEqual(len(list(filter(f, xs))), 12)
        xs[3].__dict__.clear()
        with self.assertRaises(AttributeError):
            list(map(f, xs))
        with self.assertRaises(AttributeError):
            list(filter(f, xs))

    def test_tuple_keys(self):
        xs = [Item(i * 7 % 10) for i in range(20)]
        key = lambda p: (p.n % 3, p.name)
        want = sorted((x.n % 3, x.name) for x in xs)
        for _ in range(60):
            self.assertEqual([key(x) for x in sorted(xs, key=key)], want)
            self.assertEqual(key(max(xs, key=key)), want[-1])
            self.assertEqual(key(min(xs, key=key)), want[0])
        # The first of equal keys, and keys that don't compare.
        self.assertIs(max(xs, key=lambda p: (1, p.n * 0)), xs[0])
        nans = [float("nan"), float("nan"), float("nan")]
        self.assertEqual(max([0, 1, 2], key=lambda x: (nans[x], x)), 0)
        with self.assertRaises(TypeError):
            max(xs, key=lambda p: (1, p.n if p.n else "s"))
        self.assertEqual(max([1, 3, 2], key=lambda x: ((x,), x)), 3)

    def test_truth_of_results(self):
        class Never:
            def __bool__(self):
                raise RuntimeError("asked")

        xs = [(), (1,), b"", b"x", "", "y", None, 0.0, 2.0, 0, 5]
        want = [(1,), b"x", "y", 2.0, 5]
        same = lambda x: x if x else x
        pair = lambda x: (x, x)[:0]
        for _ in range(100):
            self.assertEqual(list(filter(same, xs)), want)
            self.assertEqual(list(filter(pair, xs)), [])
        with self.assertRaises(RuntimeError):
            list(filter(lambda x: x[0], [(1,), (0,), (Never(),)]))

    def test_tracing_sees_every_call(self):
        f = lambda x: x * 2 + 1
        xs = list(range(10))
        for _ in range(100):
            list(map(f, xs))
        calls = []

        def trace(frame, event, arg):
            if event == "call" and frame.f_code is f.__code__:
                calls.append(frame.f_locals["x"])

        old = sys.gettrace()
        sys.settrace(trace)
        try:
            got = list(map(f, xs)), sorted(xs, key=f), list(filter(f, xs))
        finally:
            sys.settrace(old)
        self.assertEqual(got, ([x * 2 + 1 for x in xs], xs, xs))
        self.assertEqual(calls, xs * 3)

    def test_code_replaced_between_runs(self):
        def f(x):
            return x.n

        def g(x):
            return x.name

        xs = [Item(i) for i in range(4)]
        for _ in range(60):
            self.assertEqual(list(map(f, xs)), [0, 1, 2, 3])
        f.__code__ = g.__code__
        for _ in range(60):
            self.assertEqual(list(map(f, xs))[1], "Item1")


if __name__ == "__main__":
    unittest.main()
