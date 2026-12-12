"""Numeric vector idioms, folds over several sets and number protocols.

`starmap(f, zip(xs, ys))` steps both cursors and calls a native callback
with no pair built; `a.intersection(b, c)` and `a.difference(b, c)` of
sets fold over the operands' tables. Each must match the general paths
for ends, uneven lengths, callbacks that raise or run code, sources that
change, and operands that aren't sets.

An `except` clause whose body stores into a dict (`counts[k] = 1`,
`v = cache[k] = default`) runs without its exception being built when the
store can run no code and lets nothing die; anything that could observe
the exception (a `__setitem__`, a key's `__hash__`, a displaced value's
finalizer, an error the store raises) must still see it.
"""

import functools
import itertools
import math
import operator
import sys
import unittest
from collections import OrderedDict, defaultdict
from fractions import Fraction

N = 3000


class StarmapOverZip(unittest.TestCase):
    def test_dot_products(self):
        xs = [1.5, 2.0, -3.0, 4.25]
        ys = [2.0, 0.5, 1.0, -2.0]
        want = sum(x * y for x, y in zip(xs, ys))
        for _ in range(N):
            a = sum(itertools.starmap(operator.mul, zip(xs, ys)))
            b = sum(map(operator.mul, xs, ys))
            c = math.fsum(itertools.starmap(operator.mul, zip(xs, ys)))
        self.assertEqual(a, want)
        self.assertEqual(b, want)
        self.assertEqual(c, want)

    def test_int_and_mixed_items(self):
        for _ in range(N):
            a = list(itertools.starmap(operator.add, zip(range(4), (10, 20, 30, 40))))
            b = list(itertools.starmap(operator.sub, zip([5, 2**70, 1.5], [1, 1, True])))
            c = list(itertools.starmap(max, zip("abc", "bca")))
            d = list(itertools.starmap(operator.concat, zip(["a", "b"], ["x", "y"])))
        self.assertEqual(a, [10, 21, 32, 43])
        self.assertEqual(b, [4, 2**70 - 1, 0.5])
        self.assertEqual(c, ["b", "c", "c"])
        self.assertEqual(d, ["ax", "by"])

    def test_uneven_lengths_leave_the_longer_where_zip_does(self):
        for _ in range(N // 3):
            xs = iter([1, 2, 3, 4])
            ys = iter([10, 20])
            got = list(itertools.starmap(operator.add, zip(xs, ys)))
            self.assertEqual(got, [11, 22])
            # zip took a third item from the first before the second ended.
            self.assertEqual(list(xs), [4])
            xs = iter([1, 2])
            ys = iter([10, 20, 30])
            self.assertEqual(list(itertools.starmap(operator.add, zip(xs, ys))), [11, 22])
            self.assertEqual(list(ys), [10, 20, 30][2:])

    def test_strict_zip_raises_at_the_end(self):
        for _ in range(N // 10):
            it = itertools.starmap(operator.mul, zip([1, 2, 3], [4, 5], strict=True))
            self.assertEqual(next(it), 4)
            self.assertEqual(next(it), 10)
            with self.assertRaises(ValueError):
                next(it)

    def test_callback_that_raises_consumes_the_pair(self):
        for _ in range(N // 10):
            xs = iter([1, "a", 3])
            ys = iter([2, 2, 2])
            it = itertools.starmap(operator.sub, zip(xs, ys))
            self.assertEqual(next(it), -1)
            with self.assertRaises(TypeError):
                next(it)
            self.assertEqual(next(it), 1)
            with self.assertRaises(StopIteration):
                next(it)

    def test_python_callbacks_and_instances(self):
        class V:
            def __init__(self, v):
                self.v = v

            def __mul__(self, other):
                return self.v * other.v

        calls = []

        def f(a, b):
            calls.append(a)
            return a * b

        vs = [V(2), V(3)]
        for _ in range(N // 3):
            a = list(itertools.starmap(operator.mul, zip(vs, vs)))
            b = list(itertools.starmap(f, zip([1, 2], [3, 4])))
            c = list(itertools.starmap(lambda a, b: a - b, zip([5, 6], [1, 2])))
        self.assertEqual(a, [4, 9])
        self.assertEqual(b, [3, 8])
        self.assertEqual(c, [4, 4])
        self.assertEqual(len(calls), 2 * (N // 3))

    def test_sources_that_grow_or_alias(self):
        for _ in range(N // 3):
            xs = [1, 2]
            ys = [3, 4]
            it = itertools.starmap(operator.add, zip(xs, ys))
            self.assertEqual(next(it), 4)
            xs.append(5)
            ys.append(6)
            self.assertEqual(list(it), [6, 11])
            one = iter([1, 2, 3, 4])
            self.assertEqual(list(itertools.starmap(operator.add, zip(one, one))), [3, 7])

    def test_zip_shared_with_another_reader(self):
        for _ in range(N // 3):
            z = zip([1, 2, 3], [4, 5, 6])
            it = itertools.starmap(operator.mul, z)
            self.assertEqual(next(it), 4)
            self.assertEqual(next(z), (2, 5))
            self.assertEqual(next(it), 18)
            self.assertEqual(list(z), [])
            self.assertEqual(list(it), [])

    def test_three_sources_and_other_adapters(self):
        for _ in range(N // 3):
            a = list(itertools.starmap(lambda a, b, c: a + b + c, zip([1], [2], [3])))
            b = list(itertools.starmap(pow, zip([2, 3], [3, 2], [5, 5])))
            c = list(itertools.starmap(operator.add, enumerate([10, 20])))
            d = list(itertools.starmap(operator.add, zip(range(3), itertools.count(5))))
        self.assertEqual(a, [6])
        self.assertEqual(b, [3, 4])
        self.assertEqual(c, [10, 21])
        self.assertEqual(d, [5, 7, 9])


class FoldsOverSeveralSets(unittest.TestCase):
    def test_intersection_of_many(self):
        a = {1, 2, 3, 4, 5, 9}
        sets = [{1, 2, 3, 9}, frozenset([2, 3, 4, 9]), {3, 9, 10}]
        for _ in range(N):
            r = a.intersection(*sets)
            s = set.intersection(a, *sets)
            f = frozenset(a).intersection(*sets)
            e = a.intersection(sets[0], set(), sets[2])
        self.assertEqual(r, {3, 9})
        self.assertEqual(s, {3, 9})
        self.assertEqual(f, frozenset([3, 9]))
        self.assertIs(type(f), frozenset)
        self.assertEqual(e, set())
        self.assertEqual(a, {1, 2, 3, 4, 5, 9})

    def test_difference_of_many(self):
        a = {1, 2, 3, 4, 5, 9}
        for _ in range(N):
            r = a.difference({1}, frozenset([2, 3]), {9, 10})
            s = a.difference(a, a)
            t = a.difference(set(), set())
        self.assertEqual(r, {4, 5})
        self.assertEqual(s, set())
        self.assertEqual(t, a)
        self.assertIsNot(t, a)

    def test_operands_of_other_kinds(self):
        a = {1, 2, 3, 4}
        for _ in range(N // 3):
            self.assertEqual(a.intersection({1, 2, 3}, [2, 3, 7], (3,)), {3})
            self.assertEqual(a.intersection({1, 2}, {1: "x"}, "ab"), set())
            self.assertEqual(a.difference({1}, [2], iter((3,))), {4})
            self.assertEqual(a.intersection({1.0, 2.0, 5}, {True, 2}), {1, 2})
            with self.assertRaises(TypeError):
                a.intersection({1}, 5, {2})
            with self.assertRaises(TypeError):
                a.difference({1}, {2}, [[]])

    def test_keys_with_their_own_equality(self):
        class K:
            def __init__(self, v):
                self.v = v

            def __hash__(self):
                return hash(self.v)

            def __eq__(self, other):
                return isinstance(other, K) and self.v == other.v

        a = {K(1), K(2), K(3)}
        for _ in range(N // 10):
            r = a.intersection({K(1), K(2)}, {K(2), K(9)})
            d = a.difference({K(1)}, {K(3)}, {K(7)})
            self.assertEqual([k.v for k in r], [2])
            self.assertEqual([k.v for k in d], [2])

    def test_subclass_receivers(self):
        class S(set):
            pass

        a = S([1, 2, 3])
        for _ in range(N // 10):
            r = a.intersection({1, 2}, {2, 3})
            d = a.difference({1}, {3})
        self.assertEqual(r, {2})
        self.assertEqual(d, {2})
        self.assertIs(type(r), set)


class PairFolds(unittest.TestCase):
    def test_sum_of_a_two_source_map(self):
        xs = [1, 2, 3, 4]
        ys = [10, 20, 30, 40]
        fs = [0.5, 1.5, 2.5, 3.5]
        for _ in range(N):
            a = sum(map(operator.mul, xs, ys))
            b = sum(map(operator.mul, xs, fs))
            c = sum(itertools.starmap(operator.mul, zip(xs, ys)))
            d = sum(map(operator.sub, ys, xs), 5)
        self.assertEqual((a, b, c, d), (300, 25.0, 300, 95))

    def test_uneven_sources(self):
        for _ in range(N // 10):
            self.assertEqual(sum(map(operator.add, [1, 2, 3], [10, 20])), 33)
            self.assertEqual(sum(map(operator.add, [1, 2], (10, 20, 30))), 33)
            self.assertEqual(sum(map(operator.add, [], [1])), 0)
            it = iter([10, 20, 30])
            self.assertEqual(sum(map(operator.add, [1, 2], it)), 33)
            # (The first source ended before the second was asked again.)
            self.assertEqual(list(it), [30])
            it = iter([10, 20, 30])
            self.assertEqual(sum(map(operator.add, it, [1, 2])), 33)
            self.assertEqual(list(it), [])

    def test_one_source_twice(self):
        for _ in range(N // 10):
            it = iter([1, 2, 3, 4, 5])
            self.assertEqual(sum(map(operator.mul, it, it)), 1 * 2 + 3 * 4)
            it = iter([1, 2, 3, 4])
            self.assertEqual(list(map(operator.add, it, it)), [3, 7])

    def test_a_raising_pair(self):
        xs = [1, 2, "x", 4]
        ys = [1, 2, 3, 4]
        for _ in range(N // 10):
            m = map(operator.sub, xs, ys)
            with self.assertRaises(TypeError):
                sum(m)
            self.assertEqual(list(m), [0])
            m = map(operator.truediv, ys, [1, 0, 1, 1])
            with self.assertRaises(ZeroDivisionError):
                list(m)
            self.assertEqual(list(m), [3.0, 4.0])

    def test_big_and_mixed_items(self):
        big = 1 << 70
        for _ in range(N // 10):
            self.assertEqual(sum(map(operator.mul, [big, 2], [3, big])), 5 * big)
            self.assertEqual(list(map(operator.add, ["a", "b"], ["c", "d"])), ["ac", "bd"])
            self.assertEqual(list(map(operator.add, [[1]], [[2]])), [[1, 2]])
            self.assertEqual(list(map(operator.add, (1.5, 2), (1, 2.5))), [2.5, 4.5])

    def test_instances_with_operators(self):
        class V:
            def __init__(self, v):
                self.v = v

            def __mul__(self, other):
                return self.v * other.v

        xs = [V(1), V(2), V(3)]
        for _ in range(N // 10):
            self.assertEqual(sum(map(operator.mul, xs, xs)), 14)
            self.assertEqual(list(itertools.starmap(operator.mul, zip(xs, xs))), [1, 4, 9])


class Sumprod(unittest.TestCase):
    def test_lists_and_tuples(self):
        xs = [1.5, 2.0, -3.0, 4.25]
        ys = (2.0, 0.5, 1.0, -1.0)
        for _ in range(N):
            a = math.sumprod(xs, ys)
            b = math.sumprod([1, 2, 3], [4, 5, 6])
            c = math.sumprod(range(4), [1, 1, 1, 1])
        self.assertEqual((a, b, c), (-3.25, 32, 6))
        self.assertIs(type(b), int)

    def test_mixed_and_big(self):
        big = 1 << 70
        for _ in range(N // 10):
            self.assertEqual(math.sumprod([1, 2.5, 3], [2, 2, 1.5]), 11.5)
            self.assertEqual(math.sumprod([big, 1], [2, 3]), 2 * big + 3)
            self.assertEqual(math.sumprod([True, 2], [3, 4]), 11)
            self.assertEqual(math.sumprod([Fraction(1, 2), 1], [4, 2]), 4)
            self.assertEqual(math.sumprod([], []), 0)

    def test_uneven_lengths(self):
        for _ in range(N // 10):
            with self.assertRaises(ValueError):
                math.sumprod([1, 2], [1])
            with self.assertRaises(ValueError):
                math.sumprod([1], [1, 2])
            with self.assertRaises(ValueError):
                math.sumprod(iter([1, 2, 3]), [1, 2])

    def test_iterators_and_generators(self):
        for _ in range(N // 10):
            it = iter([1, 2, 3])
            self.assertEqual(math.sumprod(it, [1, 1, 1]), 6)
            self.assertEqual(list(it), [])
            self.assertEqual(math.sumprod((x for x in (1, 2)), (y for y in (3, 4))), 11)
            xs = [1, 2, 3]
            self.assertEqual(math.sumprod(xs, reversed(xs)), 10)

    def test_a_list_that_changes(self):
        class Grow:
            def __init__(self, xs):
                self.xs = xs

            def __mul__(self, other):
                if len(self.xs) < 6:
                    self.xs.append(1)
                    self.ys.append(1)
                return other

        for _ in range(N // 10):
            xs = []
            ys = [2, 3]
            g = Grow(xs)
            g.ys = ys
            xs.extend([g, 5])
            total = math.sumprod(xs, ys)
            self.assertEqual(len(xs), 3)
            self.assertEqual(total, 2 + 15 + 1)


class NumberAttributes(unittest.TestCase):
    def test_parts_of_ints_and_floats(self):
        def parts(x):
            return x.numerator, x.denominator, x.real, x.imag

        def fparts(x):
            return x.real, x.imag

        big = 1 << 80
        for _ in range(N):
            a = parts(7)
            b = parts(True)
            c = fparts(2.5)
            d = parts(big)
            e = (3 + 4j).real, (3 + 4j).imag
        self.assertEqual(a, (7, 1, 7, 0))
        self.assertEqual(b, (1, 1, 1, 0))
        self.assertIs(type(b[0]), int)
        self.assertEqual(c, (2.5, 0.0))
        self.assertEqual(d, (big, 1, big, 0))
        self.assertEqual(e, (3.0, 4.0))

    def test_in_expressions(self):
        def spread(xs):
            t = 0
            for x in xs:
                t += x.denominator + x.numerator * 2
            return t

        xs = [1, 2, 3, Fraction(1, 2), True]
        for _ in range(N):
            r = spread(xs)
        self.assertEqual(r, 3 + 5 + 7 + 4 + 3)

    def test_missing_names(self):
        def bad(x):
            return x.numerator_

        for _ in range(N // 10):
            with self.assertRaises(AttributeError):
                bad(3)
            with self.assertRaises(AttributeError):
                (2.5).numerator

    def test_subclasses_keep_their_own(self):
        class I(int):
            @property
            def denominator(self):
                return 99

        def den(x):
            return x.denominator

        for _ in range(N):
            a = den(I(3))
            b = den(3)
        self.assertEqual((a, b), (99, 1))


class InstanceComparisonsInExpressions(unittest.TestCase):
    def test_fractions_against_ints(self):
        f = Fraction(7, 3)
        g = Fraction(1, 3)

        def count(n):
            t = 0
            for _ in range(n):
                t += f > 1
                t += g > 1
                t += (f >= 2) + (g < 1) + (f <= g)
                t += f == 2
            return t

        self.assertEqual(count(N), 3 * N)

    def test_a_tally_under_the_operands(self):
        class P:
            def __init__(self, v):
                self.v = v

            def __lt__(self, other):
                return self.v < other.v

            def __eq__(self, other):
                if not isinstance(other, P):
                    return NotImplemented
                return self.v == other.v

            __hash__ = None

        a, b = P(1), P(2)

        def run(n):
            t = 0
            out = []
            for i in range(n):
                t += a < b
                t = t + (b < a) + (a == b) + (a != b)
                out.append((i, a < b, a == 3))
            return t, out[-1]

        self.assertEqual(run(N), (2 * N, (N - 1, True, False)))

    def test_a_comparison_that_raises(self):
        class P:
            def __lt__(self, other):
                raise KeyError("no order")

        a = P()

        def run():
            t = 10
            try:
                t += a < a
            except KeyError:
                return t
            return -1

        for _ in range(N):
            r = run()
        self.assertEqual(r, 10)

    def test_a_comparison_that_changes_class(self):
        class P:
            def __init__(self, v):
                self.v = v

            def __gt__(self, other):
                return self.v > other

        xs = [P(3), 5, P(0), 2.5, True]

        def run():
            t = 0
            for x in xs:
                t += x > 1
            return t

        for _ in range(N):
            r = run()
        self.assertEqual(r, 3)


class KeysAndRunningCallbacks(unittest.TestCase):
    def test_argmax_by_bound_getitem(self):
        xs = [3.5, 9.25, -1.0, 9.25, 0.0]
        tp = tuple(xs)
        for _ in range(N):
            a = max(range(len(xs)), key=xs.__getitem__)
            b = min(range(len(xs)), key=xs.__getitem__)
            c = max(range(len(tp)), key=tp.__getitem__)
            d = sorted(range(len(xs)), key=xs.__getitem__)
        self.assertEqual((a, b, c), (1, 2, 1))
        self.assertEqual(d, [2, 4, 0, 1, 3])

    def test_bound_getitem_edges(self):
        xs = [10, 20, 30]
        g = xs.__getitem__
        for _ in range(N // 10):
            self.assertEqual(list(map(g, [0, -1, True, -3])), [10, 30, 20, 10])
            self.assertEqual(g(slice(1, None)), [20, 30])
            with self.assertRaises(IndexError):
                g(3)
            with self.assertRaises(IndexError):
                list(map(g, [0, -4]))
            with self.assertRaises(TypeError):
                g("0")
            with self.assertRaises(TypeError):
                max(range(3), key=(1, 2, 3).__getitem__, default=None, extra=1)
        t = (1, 2, 3).__getitem__
        self.assertEqual([t(0), t(-1), t(slice(0, 2))], [1, 3, (1, 2)])

    def test_bound_getitem_of_a_list_that_shrinks(self):
        xs = [5, 6, 7, 8]
        g = xs.__getitem__
        seen = []
        with self.assertRaises(IndexError):
            for i in range(4):
                seen.append(g(i))
                if i == 1:
                    del xs[2:]
        self.assertEqual(seen, [5, 6])

    def test_accumulate_with_callbacks(self):
        xs = [3, 1, 4, 1, 5, 9, 2, 6]
        for _ in range(N):
            a = list(itertools.accumulate(xs, operator.mul))
            b = list(itertools.accumulate(xs, max))
            c = list(itertools.accumulate(xs, min))
            d = list(itertools.accumulate(xs, operator.sub))
        self.assertEqual(a, [3, 3, 12, 12, 60, 540, 1080, 6480])
        self.assertEqual(b, [3, 3, 4, 4, 5, 9, 9, 9])
        self.assertEqual(c, [3, 1, 1, 1, 1, 1, 1, 1])
        self.assertEqual(d, [3, 2, -2, -3, -8, -17, -19, -25])

    def test_accumulate_edges(self):
        big = 1 << 62
        for _ in range(N // 10):
            self.assertEqual(list(itertools.accumulate([], operator.mul)), [])
            self.assertEqual(list(itertools.accumulate([7], operator.mul)), [7])
            self.assertEqual(
                list(itertools.accumulate([big, 4, 4], operator.mul)), [big, big * 4, big * 16]
            )
            self.assertEqual(
                list(itertools.accumulate(["a", "b", "c"], operator.add)), ["a", "ab", "abc"]
            )
            self.assertEqual(
                list(itertools.accumulate([1, 2, 3], operator.mul, initial=10)), [10, 10, 20, 60]
            )
            self.assertEqual(
                list(itertools.accumulate([[1], [2]], operator.add)), [[1], [1, 2]]
            )
            a = itertools.accumulate([1, 2, "x", 4], operator.sub)
            with self.assertRaises(TypeError):
                list(a)
            self.assertEqual(list(a), [-5])
            a = itertools.accumulate([1, 2, 3, 4], operator.mul)
            self.assertEqual(next(a), 1)
            self.assertEqual(list(a), [2, 6, 24])

    def test_two_source_map_drains(self):
        xs = [1, 2, 3]
        ys = [10, 20, 30, 40]
        for _ in range(N):
            a = list(map(operator.add, xs, ys))
            b = tuple(map(operator.mul, ys, xs))
            c = list(map(max, xs, ys))
            d = list(map(pow, xs, xs))
        self.assertEqual(a, [11, 22, 33])
        self.assertEqual(b, (10, 40, 90))
        self.assertEqual(c, [10, 20, 30])
        self.assertEqual(d, [1, 4, 27])

    def test_reduce_stays_right(self):
        for _ in range(N // 10):
            self.assertEqual(functools.reduce(operator.mul, [1, 2, 3, 4]), 24)
            self.assertEqual(functools.reduce(max, [3, 9, 2]), 9)


CACHE = {}
SEEN = []


def count_up(d, k):
    try:
        d[k] += 1
    except KeyError:
        d[k] = 1


def fill(d, k, x):
    try:
        return d[k]
    except KeyError:
        v = d[k] = x
        return v


def fill_global(k):
    try:
        return CACHE[k]
    except KeyError:
        CACHE[k] = 9
    return -1


def store_other(probe, d, k, v):
    try:
        probe[k]
    except KeyError:
        d[k] = v
    return sys.exception()


def make_closure_filler():
    cache = {}

    def get(k, x):
        try:
            return cache[k]
        except KeyError:
            cache[k] = x
        return None

    return get, cache


class HandlersThatStore(unittest.TestCase):
    def test_counting(self):
        words = ["a", "b", "a", "c", "b", "a"] * 50
        for _ in range(N // 100):
            d = {}
            for w in words:
                count_up(d, w)
            self.assertEqual(d, {"a": 150, "b": 100, "c": 50})
            self.assertEqual(list(d), ["a", "b", "c"])
        d = {}
        for i in range(N):
            count_up(d, i & 7)
            count_up(d, (i & 1, "x"))
        self.assertEqual(sum(d.values()), 2 * N)
        self.assertEqual(len(d), 10)

    def test_fill_and_return(self):
        d = {}
        t = 0
        for i in range(N):
            t += fill(d, i % 50, i)
        self.assertEqual(len(d), 50)
        self.assertEqual(d[49], 49)
        self.assertEqual(t, sum(i % 50 for i in range(N)))

    def test_a_global_dict(self):
        CACHE.clear()
        r = [fill_global(i % 100) for i in range(N)]
        self.assertEqual(r.count(-1), 100)
        self.assertEqual(r.count(9), N - 100)
        self.assertEqual(len(CACHE), 100)

    def test_a_closure_dict(self):
        get, cache = make_closure_filler()
        r = [get(i % 10, i) for i in range(N)]
        self.assertEqual(r[:10], [None] * 10)
        self.assertEqual(r[10:20], list(range(10)))
        self.assertEqual(cache, {i: i for i in range(10)})

    def test_nothing_is_handled_afterwards(self):
        d = {}
        for i in range(N):
            self.assertIsNone(store_other({}, d, i & 3, i))
            self.assertIsNone(sys.exception())
        self.assertEqual(d, {0: N - 4, 1: N - 3, 2: N - 2, 3: N - 1})

    def test_a_displaced_value_dies_inside_the_clause(self):
        log = []

        class Noisy:
            def __del__(self):
                log.append(type(sys.exception()).__name__)

        d = {}
        for i in range(N // 10):
            d["k"] = Noisy()
            store_other({}, d, "k", i)
        self.assertEqual(set(log), {"KeyError"})
        self.assertEqual(len(log), N // 10)

    def test_a_displaced_value_held_elsewhere(self):
        log = []

        class Noisy:
            def __del__(self):
                log.append(type(sys.exception()).__name__)

        d = {}
        for i in range(N // 10):
            keep = d["k"] = Noisy()
            store_other({}, d, "k", i)
            del keep
        self.assertEqual(set(log), {"NoneType"})

    def test_a_setitem_that_looks(self):
        class D(dict):
            def __setitem__(self, k, v):
                SEEN.append(type(sys.exception()).__name__)
                super().__setitem__(k, v)

        del SEEN[:]
        d = D()
        for i in range(N // 10):
            store_other({}, d, i, i)
        self.assertEqual(set(SEEN), {"KeyError"})
        self.assertEqual(len(d), N // 10)

    def test_a_key_that_looks(self):
        class K:
            def __init__(self, v):
                self.v = v

            def __hash__(self):
                SEEN.append(type(sys.exception()).__name__)
                return hash(self.v)

            def __eq__(self, other):
                return self.v == other.v

        del SEEN[:]
        d = {}
        probe = {}
        for i in range(N // 10):
            try:
                probe["missing"]
            except KeyError:
                d[K(i & 3)] = i
        self.assertEqual(set(SEEN), {"KeyError"})
        self.assertEqual(len(d), 4)

    def test_a_store_that_raises(self):
        def bad(probe, d, k):
            try:
                probe[0]
            except KeyError:
                d[k] = 1

        for _ in range(N // 10):
            with self.assertRaises(TypeError) as cm:
                bad({}, {}, [])
            self.assertIsInstance(cm.exception.__context__, KeyError)
            with self.assertRaises(TypeError) as cm:
                bad({}, None, "k")
            self.assertIsInstance(cm.exception.__context__, KeyError)
            with self.assertRaises(IndexError) as cm:
                bad({}, [], 3)
            self.assertIsInstance(cm.exception.__context__, KeyError)

    def test_other_containers(self):
        xs = [0, 0, 0]
        od = OrderedDict()
        dd = defaultdict(int)
        for i in range(N):
            store_other({}, xs, i % 3, i)
            store_other({}, od, i % 5, i)
            store_other({}, dd, i % 7, i)
        self.assertEqual(xs, [N - 3, N - 2, N - 1])
        self.assertEqual(list(od), [0, 1, 2, 3, 4])
        self.assertEqual(len(dd), 7)
        self.assertIs(type(od), OrderedDict)

    def test_a_dict_being_walked(self):
        def grow(d):
            for k in d:
                try:
                    d[k, k]
                except KeyError:
                    d[k, k] = 1

        for _ in range(N // 10):
            with self.assertRaises(RuntimeError):
                grow({1: 1, 2: 2})

    def test_keys_of_many_kinds(self):
        d = {}
        keys = ["s", 3, (1, "t"), b"b", None, True, 2.5, frozenset([1]), (1, (2, 3))]
        for i in range(N):
            k = keys[i % len(keys)]
            store_other({}, d, k, i)
        self.assertEqual(len(d), len(keys))
        self.assertEqual(list(d)[:3], ["s", 3, (1, "t")])
        e = {1: "one"}
        for i in range(N // 10):
            store_other({}, e, True, "true")
            store_other({}, e, 1.0, "float")
        self.assertEqual(e, {1: "float"})
        self.assertIs(type(list(e)[0]), int)

    def test_the_dict_stores_itself(self):
        d = {}
        for i in range(N // 10):
            store_other({}, d, "self", d)
        self.assertIs(d["self"], d)

    def test_a_rebound_class_name(self):
        g = {"__builtins__": __builtins__}
        exec(
            "def f(probe, d, k):\n"
            "    try:\n"
            "        probe[k]\n"
            "    except KeyError:\n"
            "        d[k] = 1\n",
            g,
        )
        f = g["f"]
        d = {}
        for i in range(N):
            f({}, d, i & 3)
        g["KeyError"] = ValueError
        with self.assertRaises(KeyError):
            f({}, d, 99)
        self.assertNotIn(99, d)

    def test_grouping(self):
        def group(d, k, v):
            try:
                d[k].append(v)
            except KeyError:
                d[k] = [v]

        def pairs(d, a, b):
            try:
                d[a, b] += 1
            except KeyError:
                d[a, b] = 1

        def fresh(d, k):
            try:
                return d[k]
            except KeyError:
                x = d[k] = []
            return x

        d = {}
        e = {}
        f = {}
        for i in range(N):
            group(d, i % 5, i)
            pairs(e, i & 1, "k%d" % (i % 3))
            fresh(f, i % 4).append(i)
        self.assertEqual(sorted(d), [0, 1, 2, 3, 4])
        self.assertEqual(d[3][:3], [3, 8, 13])
        self.assertEqual(sum(map(len, d.values())), N)
        self.assertEqual(len(e), 6)
        self.assertEqual(sum(e.values()), N)
        self.assertEqual(f[1][:3], [1, 5, 9])
        self.assertIsNot(f[0], f[1])

    def test_built_values_in_odd_places(self):
        def list_key(probe, d, v):
            try:
                probe[0]
            except KeyError:
                d[[v]] = 1

        def list_container(probe, v):
            try:
                probe[0]
            except KeyError:
                [v, v][1] = 2
            return v

        def tuple_of_list(probe, d, v):
            try:
                probe[0]
            except KeyError:
                d[v, [v]] = 1

        for i in range(N // 10):
            with self.assertRaises(TypeError) as cm:
                list_key({}, {}, i)
            self.assertIsInstance(cm.exception.__context__, KeyError)
            self.assertEqual(list_container({}, i), i)
            with self.assertRaises(TypeError) as cm:
                tuple_of_list({}, {}, i)
            self.assertIsInstance(cm.exception.__context__, KeyError)

    def test_an_unbound_value(self):
        def f(probe, d, k, bind):
            if bind:
                v = 1
            try:
                probe[k]
            except KeyError:
                d[k] = v

        d = {}
        for i in range(N // 10):
            f({}, d, i, True)
        with self.assertRaises(UnboundLocalError) as cm:
            f({}, d, "x", False)
        self.assertIsInstance(cm.exception.__context__, KeyError)
        self.assertNotIn("x", d)


if __name__ == "__main__":
    unittest.main()
