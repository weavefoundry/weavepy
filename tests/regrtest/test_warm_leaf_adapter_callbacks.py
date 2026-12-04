"""Warm Python leaf functions called by native adapters.

`map`, `filter`, `sum`, `sorted` and the `itertools` steps call a warm
pure-leaf callback straight in its compiled code, its checks made once.
Each call must still give what the full call gives: when the function
declines an item it can't settle (a raise, an operand of another type),
when its `__code__` or defaults change between drains, when it raises
`StopIteration`, for two sources of unequal length or a strict `map`,
for sources that aren't plain sequences, and with a trace hook set.
"""

import itertools
import sys
import unittest

ROUNDS = 3000


def inc(a):
    return a + 1


def add(a, b):
    return a + b


def mul(a, b):
    return a * b


def neg(a):
    return -a


def positive(a):
    return a > 0


def scaled(a, k=3):
    return a * k


def warm(fn, *args):
    for _ in range(ROUNDS):
        fn(*args)


class Num:
    def __init__(self, v):
        self.v = v

    def __add__(self, other):
        return Num(self.v + (other.v if isinstance(other, Num) else other))

    __radd__ = __add__

    def __mul__(self, other):
        return Num(self.v * (other.v if isinstance(other, Num) else other))

    def __eq__(self, other):
        return isinstance(other, Num) and self.v == other.v

    def __hash__(self):
        return hash(self.v)

    def __repr__(self):
        return f"Num({self.v})"


class WarmLeafAdapterTests(unittest.TestCase):
    def setUp(self):
        warm(inc, 1)
        warm(add, 1, 2)
        warm(mul, 2, 3)
        warm(positive, 1)
        for _ in range(ROUNDS):
            list(map(inc, range(4)))
            list(map(add, [1, 2], [3, 4]))
            sum(map(mul, [1, 2], [3, 4]))
            list(filter(positive, [1, -1, 2]))

    def test_map_one_source(self):
        xs = list(range(-5, 50))
        for _ in range(50):
            self.assertEqual(list(map(inc, xs)), [x + 1 for x in xs])
            self.assertEqual(list(map(inc, range(10))), list(range(1, 11)))
            self.assertEqual(tuple(map(inc, tuple(xs))), tuple(x + 1 for x in xs))

    def test_map_declined_items(self):
        # Items the compiled code can't settle take the full call.
        items = [1, 2.5, Num(3), 2**80, True, -7]
        want = [2, 3.5, Num(4), 2**80 + 1, 2, -6]
        for _ in range(100):
            self.assertEqual(list(map(inc, items)), want)

    def test_map_raising_item(self):
        items = [1, 2, "x", 4]
        for _ in range(20):
            it = map(inc, items)
            with self.assertRaises(TypeError):
                list(it)
            # The raising item was taken; the rest remain.
            self.assertEqual(list(it), [5])

    def test_map_two_sources(self):
        xs, ys = list(range(30)), list(range(100, 120))
        for _ in range(50):
            self.assertEqual(list(map(add, xs, ys)), [x + y for x, y in zip(xs, ys)])
            self.assertEqual(list(map(add, ys, xs)), [y + x for x, y in zip(xs, ys)])
            self.assertEqual(list(map(mul, range(5), (2, 3, 4))), [0, 3, 8])
            self.assertEqual(sum(map(mul, xs, xs)), sum(x * x for x in xs))
            self.assertEqual(list(map(lambda a, b: a * b, xs, xs)), [x * x for x in xs])

    def test_map_two_sources_left_over(self):
        # The longer source keeps its items past the shorter one's end.
        xs, ys = [1, 2, 3, 4], [10, 20]
        for _ in range(50):
            ix, iy = iter(xs), iter(ys)
            self.assertEqual(list(map(add, ix, iy)), [11, 22])
            self.assertEqual(list(ix), [4])
            ix, iy = iter(ys), iter(xs)
            self.assertEqual(list(map(add, ix, iy)), [11, 22])
            self.assertEqual(list(iy), [3, 4])

    def test_map_two_sources_strict(self):
        for _ in range(20):
            self.assertEqual(list(map(add, [1, 2], [3, 4], strict=True)), [4, 6])
            with self.assertRaises(ValueError):
                list(map(add, [1, 2, 3], [3, 4], strict=True))
            with self.assertRaises(ValueError):
                list(map(add, [1, 2], [3, 4, 5], strict=True))

    def test_map_two_sources_declined_and_raising(self):
        for _ in range(50):
            self.assertEqual(
                list(map(add, [1, 2.5, Num(1)], [1, 1, 1])), [2, 3.5, Num(2)]
            )
            self.assertEqual(list(map(add, ["a", "b"], ["c", "d"])), ["ac", "bd"])
            it = map(add, [1, "a", 3], [1, 2, 3])
            with self.assertRaises(TypeError):
                list(it)
            self.assertEqual(list(it), [6])

    def test_same_source_twice(self):
        for _ in range(50):
            it = iter(range(6))
            self.assertEqual(list(map(add, it, it)), [1, 5, 9])

    def test_code_swap_between_drains(self):
        def f(a):
            return a + 1

        warm(f, 1)
        for _ in range(ROUNDS):
            list(map(f, range(3)))
        self.assertEqual(list(map(f, range(3))), [1, 2, 3])
        f.__code__ = neg.__code__
        self.assertEqual(list(map(f, range(3))), [0, -1, -2])
        self.assertEqual(sum(map(f, range(4))), -6)
        f.__code__ = inc.__code__
        self.assertEqual(list(map(f, range(3))), [1, 2, 3])

    def test_code_swap_mid_drain(self):
        def g(a):
            return a * 2

        warm(g, 1)
        for _ in range(ROUNDS):
            list(map(g, range(3)))

        def source():
            yield 1
            g.__code__ = neg.__code__
            yield 2
            yield 3

        self.assertEqual(list(map(g, source())), [2, -2, -3])

    def test_defaults(self):
        def h(a, k=3):
            return a * k

        warm(h, 1)
        for _ in range(ROUNDS):
            list(map(h, range(3)))
        self.assertEqual(list(map(h, range(3))), [0, 3, 6])
        h.__defaults__ = (10,)
        self.assertEqual(list(map(h, range(3))), [0, 10, 20])
        self.assertEqual(list(map(h, range(3), [2, 2, 2])), [0, 2, 4])

    def test_stop_iteration_from_callback(self):
        def stopper(a):
            if a == 3:
                raise StopIteration
            return a

        warm(stopper, 1)
        for _ in range(ROUNDS):
            list(map(stopper, range(3)))
        self.assertEqual(list(map(stopper, range(10))), [0, 1, 2])
        self.assertEqual(sum(map(stopper, range(10))), 3)

    def test_filter(self):
        xs = [3, -1, 0, 4, -2, 7]
        for _ in range(100):
            self.assertEqual(list(filter(positive, xs)), [3, 4, 7])
            self.assertEqual(list(filter(positive, range(-3, 3))), [1, 2])
            self.assertEqual(list(itertools.filterfalse(positive, xs)), [-1, 0, -2])
            self.assertEqual(list(filter(positive, [1.5, -2.0, Num(1) is None])), [1.5])

    def test_stepped(self):
        xs = list(range(20))
        for _ in range(50):
            out = []
            for v in map(inc, xs):
                out.append(v)
            self.assertEqual(out, [x + 1 for x in xs])
            out = []
            for v in map(add, xs, xs):
                out.append(v)
            self.assertEqual(out, [x * 2 for x in xs])
            self.assertEqual(sum(map(inc, xs)), sum(xs) + len(xs))
            self.assertEqual(sum(map(add, xs, xs), 5), 2 * sum(xs) + 5)
            self.assertEqual(
                list(itertools.starmap(add, [(1, 2), (3, 4)])), [3, 7]
            )
            self.assertTrue(any(map(positive, [-1, 0, 2])))
            self.assertFalse(all(map(positive, [1, 0])))

    def test_sum_mixed(self):
        for _ in range(50):
            self.assertEqual(sum(map(inc, [1, 2.5, Num(1)]), Num(0)), Num(7.5))
            self.assertAlmostEqual(sum(map(mul, [0.5, 1.5], [2, 2])), 4.0)
            self.assertEqual(sum(map(inc, iter([1, 2, 3]))), 9)

    def test_key_functions(self):
        xs = [5, -3, 2, -8, 1]
        for _ in range(100):
            self.assertEqual(sorted(xs, key=neg), [5, 2, 1, -3, -8])
            self.assertEqual(max(xs, key=neg), -8)
            self.assertEqual(min(xs, key=neg), 5)

    def test_generator_source(self):
        def gen(n):
            for i in range(n):
                yield i

        for _ in range(50):
            self.assertEqual(list(map(inc, gen(5))), [1, 2, 3, 4, 5])
            self.assertEqual(list(map(add, gen(3), gen(4))), [0, 2, 4])

    def test_heap_items_released(self):
        class Box:
            def __init__(self, v):
                self.v = v

        def read(b):
            return b.v

        warm(read, Box(1))
        for _ in range(ROUNDS):
            list(map(read, [Box(1), Box(2)]))
        boxes = [Box(i) for i in range(10)]
        self.assertEqual(list(map(read, boxes)), list(range(10)))
        self.assertEqual(list(map(read, (Box(i) for i in range(10)))), list(range(10)))
        pairs = [(Box(i), Box(i)) for i in range(5)]
        self.assertEqual(list(map(lambda a, b: a.v + b.v, *zip(*pairs))), [0, 2, 4, 6, 8])

    def test_trace_hook(self):
        calls = []

        def tracer(frame, event, arg):
            if event == "call" and frame.f_code is inc.__code__:
                calls.append(frame.f_locals.get("a"))
            return None

        sys.settrace(tracer)
        try:
            self.assertEqual(list(map(inc, [1, 2, 3])), [2, 3, 4])
            self.assertEqual(list(map(add, [1, 2], [3, 4])), [4, 6])
        finally:
            sys.settrace(None)
        self.assertEqual(calls, [1, 2, 3])


if __name__ == "__main__":
    unittest.main()
