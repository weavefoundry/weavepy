"""Pipelines of operator callables through map, sum, reduce and starmap,
and memoizing wrappers around recursive functions.

Each loop runs long enough for the compiled tiers to take it, and each
check changes something a callback settled once could have gone stale on.
"""

import functools
import itertools
import operator
import unittest

N = 3000


class Upper:
    """A value whose methods run Python code."""

    def __init__(self, s):
        self.s = s
        self.calls = 0

    def upper(self):
        self.calls += 1
        return self.s.upper()

    def strip(self, chars=None):
        self.calls += 1
        return self.s.strip(chars)


class Loud(str):
    def upper(self):
        return "!" + str.upper(self)


class Row:
    def __init__(self, v):
        self.v = v


class MethodcallerMaps(unittest.TestCase):
    def test_list_of_strings(self):
        up = operator.methodcaller("upper")
        names = ["ab", "cd", "ef", "gh"]
        for _ in range(N):
            out = list(map(up, names))
        self.assertEqual(out, ["AB", "CD", "EF", "GH"])

    def test_stored_arguments(self):
        strip = operator.methodcaller("strip", "x")
        rep = operator.methodcaller("replace", "a", "b")
        names = ["xabx", "xxaax", "a"]
        for _ in range(N):
            a = list(map(strip, names))
            b = list(map(rep, names))
        self.assertEqual(a, ["ab", "aa", "a"])
        self.assertEqual(b, ["xbbx", "xxbbx", "b"])

    def test_keyword_arguments(self):
        split = operator.methodcaller("split", sep=",", maxsplit=1)
        for _ in range(N):
            out = list(map(split, ["a,b,c", "d"]))
        self.assertEqual(out, [["a", "b,c"], ["d"]])

    def test_mixed_kinds_of_item(self):
        up = operator.methodcaller("upper")
        o = Upper("zz")
        items = ["ab", b"cd", Loud("ef"), o, bytearray(b"gh"), "ij"]
        for _ in range(N):
            out = list(map(up, items))
        self.assertEqual(out, ["AB", b"CD", "!EF", "ZZ", bytearray(b"GH"), "IJ"])
        self.assertEqual(o.calls, N)

    def test_missing_method_raises_where_it_stood(self):
        up = operator.methodcaller("upper")
        items = ["ab", "cd", 5, "ef"]
        for _ in range(N // 10):
            it = map(up, items)
            got = []
            with self.assertRaises(AttributeError):
                for x in it:
                    got.append(x)
            self.assertEqual(got, ["AB", "CD"])
            self.assertEqual(next(it), "EF")
            with self.assertRaises(AttributeError):
                list(map(up, items))

    def test_wrong_arguments_raise(self):
        bad = operator.methodcaller("upper", 1)
        for _ in range(N // 10):
            with self.assertRaises(TypeError):
                list(map(bad, ["ab"]))

    def test_source_grows_during_drain(self):
        class Grower:
            def __init__(self, xs):
                self.xs = xs

            def upper(self):
                if len(self.xs) < 6:
                    self.xs.append("late")
                return "G"

        up = operator.methodcaller("upper")
        for _ in range(N // 10):
            xs = ["ab"]
            xs.append(Grower(xs))
            xs.append("cd")
            self.assertEqual(list(map(up, xs)), ["AB", "G", "CD", "LATE"])

    def test_join_of_nested_maps(self):
        get = operator.itemgetter("name")
        up = operator.methodcaller("upper")
        rows = [{"name": "ab"}, {"name": "cd"}, {"name": "ef"}]
        for _ in range(N):
            s = ",".join(map(up, map(get, rows)))
            n = sum(map(len, map(get, rows)))
        self.assertEqual(s, "AB,CD,EF")
        self.assertEqual(n, 6)

    def test_nested_map_stops_at_a_bad_row(self):
        get = operator.itemgetter("name")
        up = operator.methodcaller("upper")
        rows = [{"name": "ab"}, {"nom": "cd"}, {"name": "ef"}]
        for _ in range(N // 10):
            it = map(up, map(get, rows))
            self.assertEqual(next(it), "AB")
            with self.assertRaises(KeyError):
                next(it)
            with self.assertRaises(KeyError):
                list(map(up, map(get, rows)))

    def test_sorted_and_tuple_drains(self):
        low = operator.methodcaller("lower")
        for _ in range(N):
            a = sorted(map(low, ["B", "a", "C"]))
            b = tuple(map(low, ("B", "a")))
            c = set(map(low, ["B", "b"]))
        self.assertEqual(a, ["a", "b", "c"])
        self.assertEqual(b, ("b", "a"))
        self.assertEqual(c, {"b"})


class GetterFolds(unittest.TestCase):
    def test_sum_of_item_getter(self):
        get = operator.itemgetter("v")
        rows = [{"v": i} for i in range(8)]
        for _ in range(N):
            t = sum(map(get, rows))
        self.assertEqual(t, 28)

    def test_sum_of_attr_getter_and_start(self):
        get = operator.attrgetter("v")
        rows = [Row(i) for i in range(8)]
        for _ in range(N):
            t = sum(map(get, rows), 100)
        self.assertEqual(t, 128)

    def test_sum_of_floats_and_mixed(self):
        get = operator.itemgetter(1)
        rows = [(0, 0.5), (0, 2), (0, True), (0, 1.25)]
        for _ in range(N):
            t = sum(map(get, rows))
        self.assertEqual(t, 4.75)

    def test_sum_of_non_scalars(self):
        get = operator.itemgetter("v")
        rows = [{"v": [1]}, {"v": [2, 3]}, {"v": []}]
        for _ in range(N):
            t = sum(map(get, rows), [])
        self.assertEqual(t, [1, 2, 3])

    def test_sum_with_an_addition_that_runs_code(self):
        seen = []

        class Num:
            def __init__(self, n):
                self.n = n

            def __radd__(self, other):
                seen.append(other)
                return other + self.n

        get = operator.itemgetter("v")
        rows = [{"v": 1}, {"v": Num(10)}, {"v": 2}, {"v": Num(20)}]
        for _ in range(N // 10):
            del seen[:]
            self.assertEqual(sum(map(get, rows)), 33)
            self.assertEqual(seen, [1, 13])

    def test_missing_key_raises_after_partial_sum(self):
        get = operator.itemgetter("v")
        rows = [{"v": 1}, {"w": 2}, {"v": 3}]
        for _ in range(N // 10):
            it = map(get, rows)
            with self.assertRaises(KeyError):
                sum(it)
            self.assertEqual(next(it), 3)

    def test_overflow_into_big_ints(self):
        get = operator.itemgetter(0)
        rows = [(2**62,), (2**62,), (2**62,), (1,)]
        for _ in range(N):
            t = sum(map(get, rows))
        self.assertEqual(t, 3 * 2**62 + 1)

    def test_list_and_max_of_getters(self):
        get = operator.itemgetter("name")
        pair = operator.itemgetter("a", "b")
        rows = [{"name": "x", "a": 1, "b": 2}, {"name": "y", "a": 3, "b": 0}]
        for _ in range(N):
            names = list(map(get, rows))
            top = max(map(pair, rows))
        self.assertEqual(names, ["x", "y"])
        self.assertEqual(top, (3, 0))

    def test_dict_subclass_rows(self):
        class Default(dict):
            def __missing__(self, key):
                return 7

        get = operator.itemgetter("v")
        rows = [{"v": 1}, Default(), Default(v=2)]
        for _ in range(N):
            t = sum(map(get, rows))
        self.assertEqual(t, 10)


class ReduceAndStarmap(unittest.TestCase):
    def test_bitwise_reduce(self):
        vs = [3, 5, 9, 17, 6]
        for _ in range(N):
            x = functools.reduce(operator.xor, vs, 0)
            a = functools.reduce(operator.and_, vs, 0xFF)
            o = functools.reduce(operator.or_, vs)
        self.assertEqual((x, a, o), (3 ^ 5 ^ 9 ^ 17 ^ 6, 0, 31))

    def test_bitwise_of_other_types(self):
        for _ in range(N):
            a = operator.and_(True, False)
            b = operator.or_({1}, {2})
            c = operator.xor(2**70, 1)
            d = operator.and_(-1, 2**65 + 5)
            e = operator.xor(True, True)
        self.assertIs(a, False)
        self.assertEqual(b, {1, 2})
        self.assertEqual(c, 2**70 + 1)
        self.assertEqual(d, 2**65 + 5)
        self.assertIs(e, False)
        with self.assertRaises(TypeError):
            operator.xor(1, 1.5)
        with self.assertRaises(TypeError):
            operator.and_("a", 1)

    def test_starmap_of_operators(self):
        for _ in range(N):
            t = sum(itertools.starmap(operator.mul, zip(range(6), range(6))))
            p = list(itertools.starmap(pow, [(2, 3), (3, 2), (2, 5, 7)]))
            s = list(itertools.starmap(operator.add, [("a", "b"), ([1], [2])]))
        self.assertEqual(t, 55)
        self.assertEqual(p, [8, 9, 4])
        self.assertEqual(s, ["ab", [1, 2]])

    def test_starmap_errors(self):
        for _ in range(N // 10):
            it = itertools.starmap(operator.mul, [(2, 3), (1,), (4, 5)])
            self.assertEqual(next(it), 6)
            with self.assertRaises(TypeError):
                next(it)
            self.assertEqual(next(it), 20)
            with self.assertRaises(TypeError):
                list(itertools.starmap(operator.add, [(1, "a")]))

    def test_starmap_of_python_values(self):
        class V:
            def __init__(self, n):
                self.n = n

            def __mul__(self, other):
                return V(self.n * other.n)

        for _ in range(N // 3):
            out = list(itertools.starmap(operator.mul, [(V(2), V(3)), (V(4), V(5))]))
        self.assertEqual([v.n for v in out], [6, 20])


def memoize(fn):
    cache = {}

    def wrapper(*args):
        v = cache.get(args)
        if v is None:
            v = cache[args] = fn(*args)
        return v

    wrapper.cache = cache
    return wrapper


def memoize_try(fn):
    cache = {}

    @functools.wraps(fn)
    def wrapper(*args):
        try:
            return cache[args]
        except KeyError:
            v = cache[args] = fn(*args)
            return v

    wrapper.cache = cache
    return wrapper


@memoize
def collatz(k):
    return 0 if k == 1 else 1 + collatz(k // 2 if k % 2 == 0 else 3 * k + 1)


@memoize_try
def collatz_try(k):
    return 0 if k == 1 else 1 + collatz_try(k // 2 if k % 2 == 0 else 3 * k + 1)


@memoize
def binom(n, k):
    if k == 0 or k == n:
        return 1
    return binom(n - 1, k - 1) + binom(n - 1, k)


@memoize
def with_default(a, b=10):
    return a + b


class MemoWrappers(unittest.TestCase):
    def test_recursion_through_the_wrapper(self):
        t = 0
        for _ in range(N // 3):
            collatz.cache.clear()
            for k in range(1, 12):
                t += collatz(k)
        self.assertEqual(t, (N // 3) * 81)
        self.assertEqual(collatz(27), 111)

    def test_recursion_through_a_try_wrapper(self):
        t = 0
        for _ in range(N // 3):
            collatz_try.cache.clear()
            for k in range(1, 12):
                t += collatz_try(k)
        self.assertEqual(t, (N // 3) * 81)
        self.assertEqual(collatz_try.__name__, "collatz_try")

    def test_two_arguments_and_defaults(self):
        t = 0
        for _ in range(N // 3):
            binom.cache.clear()
            with_default.cache.clear()
            t += binom(8, 3) + with_default(1) + with_default(1, 2)
        self.assertEqual(t, (N // 3) * (56 + 11 + 3))

    def test_wrong_arity_raises_each_time(self):
        for _ in range(N // 3):
            with self.assertRaises(TypeError):
                collatz(1, 2)
            with self.assertRaises(TypeError):
                collatz()
        self.assertNotIn((1, 2), collatz.cache)

    def test_deep_recursion_raises(self):
        @memoize
        def down(k):
            return 0 if k == 0 else 1 + down(k - 1)

        for _ in range(3):
            down.cache.clear()
            with self.assertRaises(RecursionError):
                down(10**6)
        down.cache.clear()
        self.assertEqual(down(50), 50)

    def test_rebound_name_is_seen(self):
        calls = []

        @memoize
        def f(k):
            return 0 if k <= 0 else 1 + g(k - 1)

        def g_plain(k):
            calls.append(k)
            return f(k)

        g = f
        t = 0
        for _ in range(N // 3):
            f.cache.clear()
            t += f(5)
        self.assertEqual(t, (N // 3) * 5)
        g = g_plain
        f.cache.clear()
        self.assertEqual(f(4), 4)
        self.assertEqual(calls, [3, 2, 1, 0])


class NestedEquality(unittest.TestCase):
    def config(self, i=1):
        return {
            "a": [1, 2, {"b": (3, 4), "c": [i, None]}],
            "d": {"e": {"f": "g" * 3}},
            "h": {1, 2, 3},
            "k": [b"x", 1.5, True, frozenset({1}), 2**70],
        }

    def test_equal_and_unequal_configs(self):
        a, b = self.config(), self.config()
        c = self.config(2)
        t = 0
        for _ in range(N):
            t += (a == b) + (a != b) * 10 + (a == c) * 100 + (a != c) * 1000
        self.assertEqual(t, N * 1001)

    def test_one_leaf_changed_each_way(self):
        base = self.config()
        for path, value, want in [
            (("a", 2, "c", 1), 0, False),
            (("a", 2, "b"), (3, 5), False),
            (("a", 2, "b"), [3, 4], False),
            (("d", "e", "f"), "ggh", False),
            (("h",), {1, 2}, False),
            (("h",), frozenset({1, 2, 3}), True),
            (("k", 0), "x", False),
            (("k", 1), 1.25, False),
            (("k", 2), 1.0, True),
            (("k", 3), {1}, True),
            (("k", 4), 2**70 + 1, False),
        ]:
            other = self.config()
            at = other
            for key in path[:-1]:
                at = at[key]
            at[path[-1]] = value
            for _ in range(N // 10):
                self.assertEqual(base == other, want, path)
                self.assertEqual(base != other, not want, path)

    def test_numbers_that_are_equal_across_types(self):
        a = [1, 1.0, True, {"k": 2}, (0, None)]
        b = [1.0, 1, 1, {"k": 2.0}, (False, None)]
        for _ in range(N):
            self.assertTrue(a == b)
            self.assertFalse(a != b)

    def test_nan_items(self):
        nan = float("nan")
        a = [1, {"x": nan}]
        b = [1, {"x": nan}]
        c = [1, {"x": float("nan")}]
        for _ in range(N):
            self.assertTrue(a == b)
            self.assertFalse(a == c)

    def test_items_whose_eq_runs_code(self):
        calls = []

        class Any:
            def __eq__(self, other):
                calls.append(other)
                return True

        class Never:
            def __eq__(self, other):
                return False

        a = [1, {"x": [Any(), 2]}, 3]
        b = [1, {"x": ["anything", 2]}, 3]
        n = Never()
        for _ in range(N // 10):
            del calls[:]
            self.assertTrue(a == b)
            self.assertTrue(b == a)
            self.assertEqual(calls, ["anything", "anything"])
            self.assertTrue([n] == [n])
            self.assertFalse([n] == [Never()])
            self.assertFalse({"k": [n, 1]} != {"k": [n, 1]})

    def test_eq_that_raises_inside(self):
        class Boom:
            def __eq__(self, other):
                raise ZeroDivisionError

        a = {"k": [1, (2, Boom())]}
        b = {"k": [1, (2, Boom())]}
        for _ in range(N // 10):
            with self.assertRaises(ZeroDivisionError):
                a == b
            self.assertTrue(a == a)

    def test_lists_that_hold_themselves(self):
        a = [1]
        a.append(a)
        b = [1]
        b.append(b)
        d = {"k": [1]}
        d["k"].append(d)
        e = {"k": [1]}
        e["k"].append(e)
        for _ in range(20):
            self.assertTrue(a == a)
            with self.assertRaises(RecursionError):
                a == b
            with self.assertRaises(RecursionError):
                d == e

    def test_deep_nesting(self):
        def nest(depth, leaf):
            v = leaf
            for i in range(depth):
                v = [v] if i % 2 else {"k": v}
            return v

        for depth in (3, 9, 17, 40):
            a, b, c = nest(depth, 1), nest(depth, 1), nest(depth, 2)
            for _ in range(N // 10):
                self.assertTrue(a == b)
                self.assertFalse(a == c)
                self.assertTrue(a != c)

    def test_ordering_through_nested_items(self):
        for _ in range(N):
            self.assertTrue([1, {"a": 1}, 2] < [1, {"a": 1}, 3])
            self.assertTrue((1, None, "a") < (1, None, "b"))
            self.assertTrue([1, [2, {3}]] <= [1, [2, {3}]])
        with self.assertRaises(TypeError):
            [1, {"a": 1}] < [1, {"a": 2}]
        with self.assertRaises(TypeError):
            [1, None] < [1, 2]
        self.assertTrue([1, None] < [1, None, 2])


class AccumulateOverAdapters(unittest.TestCase):
    def test_chain_of_ranges(self):
        for _ in range(N):
            out = list(itertools.accumulate(itertools.chain(range(5), range(3))))
        self.assertEqual(out, [0, 1, 3, 6, 10, 10, 11, 13])

    def test_islice_and_zip_sources(self):
        for _ in range(N):
            a = list(itertools.accumulate(itertools.islice(itertools.count(1), 5)))
            b = list(itertools.accumulate(itertools.chain([0.5], [1.5, 2.0])))
            c = list(itertools.accumulate(itertools.chain([(1,)], [(2,), (3,)])))
        self.assertEqual(a, [1, 3, 6, 10, 15])
        self.assertEqual(b, [0.5, 2.0, 4.0])
        self.assertEqual(c, [(1,), (1, 2), (1, 2, 3)])

    def test_mixed_items_keep_their_order(self):
        class Num:
            def __init__(self, n):
                self.n = n

            def __radd__(self, other):
                return other + self.n

        for _ in range(N // 3):
            it = itertools.accumulate(itertools.chain([1, 2], [Num(10), 3], [0.5]))
            self.assertEqual(list(it), [1, 3, 13, 16, 16.5])
            it = itertools.accumulate(itertools.chain([1], [2**62, 2**62, 2**62]))
            self.assertEqual(list(it), [1, 2**62 + 1, 2**63 + 1, 3 * 2**62 + 1])

    def test_error_leaves_the_rest(self):
        for _ in range(N // 10):
            it = itertools.accumulate(itertools.chain([1, 2], ["a", 4]))
            self.assertEqual(next(it), 1)
            self.assertEqual(next(it), 3)
            with self.assertRaises(TypeError):
                next(it)
            self.assertEqual(next(it), 7)
            with self.assertRaises(StopIteration):
                next(it)

    def test_initial_and_for_loop(self):
        t = 0
        for _ in range(N):
            for v in itertools.accumulate(itertools.chain(range(3), range(2)), initial=10):
                t += v
        self.assertEqual(t, N * (10 + 10 + 11 + 13 + 13 + 14))


def ticker(log=None):
    n = 0
    while True:
        got = yield n
        n += 1 if got is None else got


def guarded(log):
    try:
        while True:
            yield 1
    finally:
        log.append("closed")


def stubborn():
    try:
        yield 1
    except GeneratorExit:
        pass
    yield 2


class GeneratorClose(unittest.TestCase):
    def test_close_suspended_started_and_unstarted(self):
        t = 0
        for _ in range(N):
            g = ticker()
            next(g)
            self.assertIsNone(g.close())
            h = ticker()
            h.close()
            t += (g.gi_frame is None) + (h.gi_frame is None)
            with self.assertRaises(StopIteration):
                next(g)
            h.close()
        self.assertEqual(t, 2 * N)

    def test_close_runs_finally(self):
        log = []
        for _ in range(N):
            g = guarded(log)
            next(g)
            g.close()
            u = guarded(log)
            u.close()
        self.assertEqual(len(log), N)

    def test_close_that_is_ignored(self):
        for _ in range(N // 10):
            g = stubborn()
            next(g)
            with self.assertRaises(RuntimeError):
                g.close()
            g.close()

    def test_close_takes_no_arguments(self):
        g = ticker()
        next(g)
        for _ in range(N // 10):
            with self.assertRaises(TypeError):
                g.close(1)
        self.assertEqual(g.send(5), 5)

    def test_close_of_a_running_generator(self):
        def body():
            with self.assertRaises(ValueError):
                me.close()
            yield 1

        for _ in range(N // 10):
            me = body()
            self.assertEqual(next(me), 1)
            me.close()

    def test_one_site_many_kinds(self):
        class Closer:
            def __init__(self):
                self.n = 0

            def close(self):
                self.n += 1

        c = Closer()
        log = []
        for i in range(N):
            if i % 3 == 0:
                x = ticker()
                next(x)
            elif i % 3 == 1:
                x = c
            else:
                x = guarded(log)
                next(x)
            x.close()
        self.assertEqual(c.n, N // 3)
        self.assertEqual(len(log), N // 3)

    def test_close_of_a_delegating_generator(self):
        log = []

        def outer():
            yield from guarded(log)

        for _ in range(N // 3):
            g = outer()
            next(g)
            g.close()
        self.assertEqual(len(log), N // 3)

    def test_coroutine_close(self):
        async def co():
            return 1

        for _ in range(N // 3):
            c = co()
            self.assertIsNone(c.close())
            c.close()


class PairLoopsOverItertools(unittest.TestCase):
    def test_product_of_two(self):
        t = 0
        for _ in range(N):
            for a, b in itertools.product(range(4), repeat=2):
                t += a * b
        self.assertEqual(t, N * 36)
        self.assertEqual(
            [(a, b) for a, b in itertools.product("ab", (1, 2, 3))],
            [("a", 1), ("a", 2), ("a", 3), ("b", 1), ("b", 2), ("b", 3)],
        )

    def test_product_with_an_empty_pool(self):
        for _ in range(N // 3):
            self.assertEqual([a for a, b in itertools.product([1, 2], [])], [])
            self.assertEqual([a for a, b in itertools.product([], [1, 2])], [])
            self.assertEqual([(a, b) for a, b in itertools.product([1], [2])], [(1, 2)])

    def test_product_mixed_with_next(self):
        for _ in range(N // 3):
            it = itertools.product((1, 2), (3, 4))
            self.assertEqual(next(it), (1, 3))
            got = []
            for a, b in it:
                got.append(a * 10 + b)
                if len(got) == 2:
                    break
            self.assertEqual(got, [14, 23])
            self.assertEqual(list(it), [(2, 4)])
            self.assertEqual(list(it), [])

    def test_sum_of_genexpr_over_product(self):
        for _ in range(N):
            t = sum(a * b for a, b in itertools.product(range(4), repeat=2))
        self.assertEqual(t, 36)

    def test_combinations_of_two(self):
        xs = [1, 2, 3, 4, 5]
        t = 0
        for _ in range(N):
            for a, b in itertools.combinations(xs, 2):
                t += a * b
        self.assertEqual(t, N * 85)
        for n in range(5):
            want = [(a, b) for a in range(n) for b in range(a + 1, n)]
            for _ in range(N // 30):
                got = [(a, b) for a, b in itertools.combinations(range(n), 2)]
                self.assertEqual(got, want, n)

    def test_combinations_mixed_with_next(self):
        for _ in range(N // 3):
            it = itertools.combinations("abcd", 2)
            self.assertEqual(next(it), ("a", "b"))
            got = [a + b for a, b in it]
            self.assertEqual(got, ["ac", "ad", "bc", "bd", "cd"])
            self.assertEqual(list(it), [])

    def test_zip_longest_fill(self):
        words = ["a", "b", "c", "d", "e"]
        for _ in range(N):
            a = list(itertools.zip_longest(words, range(3), fillvalue=0))
            b = list(itertools.zip_longest(range(2), words))
            c = [(x, y) for x, y in itertools.zip_longest([1], [2, 3, 4], fillvalue="-")]
        self.assertEqual(a, [("a", 0), ("b", 1), ("c", 2), ("d", 0), ("e", 0)])
        self.assertEqual(b, [(0, "a"), (1, "b"), (None, "c"), (None, "d"), (None, "e")])
        self.assertEqual(c, [(1, 2), ("-", 3), ("-", 4)])

    def test_zip_longest_source_grows_after_its_end(self):
        for _ in range(N // 10):
            xs = [1]
            it = itertools.zip_longest(xs, [1, 2, 3], fillvalue=0)
            self.assertEqual(next(it), (1, 1))
            self.assertEqual(next(it), (0, 2))
            xs.append(9)
            self.assertEqual(next(it), (0, 3))
            with self.assertRaises(StopIteration):
                next(it)


class StarCallsOfBuiltinMethods(unittest.TestCase):
    def test_union_and_intersection_of_spread_arguments(self):
        maps = [{"a": 1}, {"a": 2, "b": 3}]
        sets = [{1, 2, 3}, {2, 3, 4}, {3, 4}]
        base = {0}
        for _ in range(N):
            a = set().union(*maps)
            b = base.union(*sets)
            c = {1, 2, 3, 9}.intersection(*sets)
            d = base.union(*[])
            e = {1, 2, 3}.difference(*[[1], (2,)])
        self.assertEqual(a, {"a", "b"})
        self.assertEqual(b, {0, 1, 2, 3, 4})
        self.assertEqual(c, {3})
        self.assertEqual(d, {0})
        self.assertIsNot(d, base)
        self.assertEqual(e, {3})

    def test_spread_arguments_that_raise(self):
        for _ in range(N // 10):
            with self.assertRaises(TypeError):
                set().union(*[1])
            with self.assertRaises(TypeError):
                set().union(*[[[]]])
            with self.assertRaises(TypeError):
                {1}.intersection(*[{1}, 5])

    def test_spread_arguments_that_run_code(self):
        class Keys:
            def __init__(self):
                self.n = 0

            def __iter__(self):
                self.n += 1
                return iter((1, 2))

        k = Keys()
        for _ in range(N // 3):
            self.assertEqual(set().union(*[k, {3}]), {1, 2, 3})
        self.assertEqual(k.n, N // 3)

    def test_chainmap_len(self):
        import collections

        cm = collections.ChainMap({"a": 1}, {"a": 2, "b": 3})
        t = 0
        for _ in range(N):
            t += len(cm)
        self.assertEqual(t, 2 * N)

    def test_format_and_join_read_off_constants(self):
        xs = ["a", "b"]
        t = 0
        for _ in range(N):
            j = ",".join
            f = "{}-{}".format
            ix = (1, 2, 3).index
            t += len(j(xs)) + len("{} {}".format(*xs)) + len(f(*xs)) + ix(3)
            t += len(b"%d".__mod__(5)) + (1.5).is_integer() + len([].copy())
        self.assertEqual(t, N * (3 + 3 + 3 + 2 + 1))

    def test_format_star_errors(self):
        for _ in range(N // 10):
            with self.assertRaises(IndexError):
                "{} {}".format(*["a"])
            with self.assertRaises(AttributeError):
                "abc".nothing


class DequeFromRanges(unittest.TestCase):
    def test_bounded_deque_of_a_range(self):
        import collections

        for _ in range(N):
            d = collections.deque(range(10), maxlen=12)
            e = collections.deque(range(10), maxlen=4)
            f = collections.deque(range(10, 0, -3), 3)
            g = collections.deque(range(5), maxlen=0)
        self.assertEqual((list(d), d.maxlen), (list(range(10)), 12))
        self.assertEqual((list(e), e.maxlen), ([6, 7, 8, 9], 4))
        self.assertEqual(list(f), [7, 4, 1])
        self.assertEqual(list(g), [])
        d.rotate(3)
        d.appendleft(99)
        d.extend((1, 2, 3))
        self.assertEqual(list(d), [8, 9, 0, 1, 2, 3, 4, 5, 6, 1, 2, 3])
        self.assertEqual(len(d), 12)

    def test_bounded_deque_in_an_arithmetic_loop(self):
        import collections

        t = 0
        for i in range(N * 3):
            d = collections.deque(range(10), maxlen=12)
            d.rotate(3)
            d.appendleft(99)
            d.extend((1, 2, 3))
            e = collections.deque(maxlen=2)
            e.append(i)
            f = collections.deque((i, i + 1, i + 2), maxlen=2)
            t += d[0] + d[-1] + len(d) + len(e) + f[0] - i
        self.assertEqual(t, N * 3 * (8 + 3 + 12 + 1 + 1))
        with self.assertRaises(TypeError):
            for i in range(3):
                collections.deque(range(3), maxlen=2, extra=1)
        with self.assertRaises(TypeError):
            for i in range(3):
                collections.deque(range(3), iterable=())

    def test_extend_with_ranges(self):
        import collections

        for _ in range(N):
            d = collections.deque(maxlen=5)
            d.extend(range(8))
            d.extendleft(range(100, 102))
            e = collections.deque([1])
            e.extend(range(3))
            e.extendleft(range(3))
        self.assertEqual(list(d), [101, 100, 3, 4, 5])
        self.assertEqual(list(e), [2, 1, 0, 1, 0, 1, 2])

    def test_long_and_big_ranges(self):
        import collections

        d = collections.deque(range(100000), maxlen=3)
        self.assertEqual(list(d), [99997, 99998, 99999])
        e = collections.deque(maxlen=2)
        e.extend(range(5000))
        self.assertEqual(list(e), [4998, 4999])
        f = collections.deque(range(2**70, 2**70 + 3), maxlen=2)
        self.assertEqual(list(f), [2**70 + 1, 2**70 + 2])

    def test_bad_maxlen(self):
        import collections

        for _ in range(N // 10):
            with self.assertRaises(ValueError):
                collections.deque(range(3), maxlen=-1)
            with self.assertRaises(TypeError):
                collections.deque(range(3), maxlen="2")


class BytesPercent(unittest.TestCase):
    def test_zero_padded_and_width(self):
        for i in range(N):
            a = b"name%04d" % (i & 7)
            b = b"%3d|%05d|%d" % (i & 7, -(i & 7), i & 7)
            c = b"%02d:%02d" % (7, 123)
        self.assertEqual(a, b"name0007")
        self.assertEqual(b, b"  7|-0007|7")
        self.assertEqual(c, b"07:123")

    def test_other_flags_and_types(self):
        for _ in range(N // 3):
            self.assertEqual(b"%-4d|" % 7, b"7   |")
            self.assertEqual(b"%+04d" % 7, b"+007")
            self.assertEqual(b"%04x" % 255, b"00ff")
            self.assertEqual(b"%5s|" % b"ab", b"   ab|")
            self.assertEqual(b"%04d" % True, b"0001")
            self.assertEqual(b"%04d" % 2**70, b"1180591620717411303424")
            self.assertEqual(b"%04.1f" % 1.25, b"01.2")
            self.assertEqual(b"%0d%%" % 5, b"5%")
            self.assertEqual(b"%010d" % -42, b"-000000042")
        with self.assertRaises(TypeError):
            b"%04d" % "x"
        with self.assertRaises(TypeError):
            b"%04d" % (1, 2)
        with self.assertRaises(ValueError):
            b"%04" % 1


class OrderedDictFromGenerators(unittest.TestCase):
    def test_pairs_from_a_generator(self):
        import collections

        words = "the quick brown fox jumps over the lazy dog".split()
        for _ in range(N):
            od = collections.OrderedDict((w, len(w)) for w in words)
            od2 = collections.OrderedDict()
            od2.update(((w, i) for i, w in enumerate(words)), zed=0)
        self.assertEqual(list(od), ["the", "quick", "brown", "fox", "jumps", "over", "lazy", "dog"])
        self.assertEqual(od["the"], 3)
        self.assertEqual(list(od2.items())[0], ("the", 6))
        self.assertEqual(list(od2)[-1], "zed")
        self.assertEqual(len(od2), 9)

    def test_keys_of_every_kind(self):
        import collections

        class Key:
            def __init__(self, v):
                self.v = v

            def __hash__(self):
                return hash(self.v)

            def __eq__(self, other):
                return isinstance(other, Key) and self.v == other.v

        for _ in range(N // 10):
            keys = [1, "a", (1, 2), 2.5, None, Key(1), Key(1), b"x", frozenset([1]), True]
            od = collections.OrderedDict((k, i) for i, k in enumerate(keys))
            self.assertEqual(len(od), 8)
            self.assertEqual(od[1], 9)
            self.assertEqual(od[Key(1)], 6)
            self.assertEqual(list(od)[1:5], ["a", (1, 2), 2.5, None])
            with self.assertRaises(TypeError):
                collections.OrderedDict((k, 1) for k in ["a", [], "b"])

    def test_items_that_are_not_pair_tuples(self):
        import collections

        def odd():
            yield ("a", 1)
            yield ["b", 2]
            yield "cd"
            yield iter(("e", 5))
            yield ("f", 6)

        for _ in range(N // 3):
            od = collections.OrderedDict(odd())
        self.assertEqual(list(od.items()), [("a", 1), ("b", 2), ("c", "d"), ("e", 5), ("f", 6)])

    def test_bad_items_keep_what_came_before(self):
        import collections

        def gen(bad):
            yield ("a", 1)
            yield ("b", 2)
            yield bad
            yield ("never", 0)

        for bad, exc in (((1, 2, 3), ValueError), ((1,), ValueError), (5, TypeError), ((), ValueError)):
            for _ in range(N // 30):
                od = collections.OrderedDict(z=0)
                g = gen(bad)
                with self.assertRaises(exc):
                    od.update(g)
                self.assertEqual(list(od), ["z", "a", "b"])
                self.assertEqual(next(g), ("never", 0))

    def test_generator_that_raises_or_reads_the_dict(self):
        import collections

        def boom():
            yield ("a", 1)
            raise KeyError("boom")

        def reads(od):
            for i in range(4):
                yield (i, len(od))

        for _ in range(N // 3):
            od = collections.OrderedDict()
            with self.assertRaises(KeyError):
                od.update(boom())
            self.assertEqual(list(od.items()), [("a", 1)])
            od = collections.OrderedDict()
            od.update(reads(od))
            self.assertEqual(list(od.items()), [(0, 0), (1, 1), (2, 2), (3, 3)])

    def test_generator_already_started_or_finished(self):
        import collections

        for _ in range(N // 3):
            g = ((i, i * i) for i in range(5))
            self.assertEqual(next(g), (0, 0))
            od = collections.OrderedDict(g)
            self.assertEqual(list(od.items()), [(1, 1), (2, 4), (3, 9), (4, 16)])
            self.assertEqual(collections.OrderedDict(g), collections.OrderedDict())
            od.update(g)
            self.assertEqual(len(od), 4)

    def test_generator_feeding_itself(self):
        import collections

        od = collections.OrderedDict()

        def selfish():
            yield ("a", 1)
            od.update(g)
            yield ("b", 2)

        g = selfish()
        with self.assertRaises(ValueError):
            od.update(g)
        self.assertEqual(list(od), ["a"])

    def test_subclass_with_its_own_setitem(self):
        import collections

        class Loud(collections.OrderedDict):
            def __setitem__(self, key, value):
                super().__setitem__(key, value * 2)

        class Quiet(collections.OrderedDict):
            pass

        for _ in range(N // 3):
            a = Loud((i, i) for i in range(4))
            b = Quiet((i, i) for i in range(4))
        self.assertEqual(list(a.items()), [(0, 0), (1, 2), (2, 4), (3, 6)])
        self.assertEqual(list(b.items()), [(0, 0), (1, 1), (2, 2), (3, 3)])
        self.assertIs(type(b), Quiet)

    def test_moves_and_restores_while_filling(self):
        import collections

        for _ in range(N // 3):
            od = collections.OrderedDict((k, i) for i, k in enumerate("abcab"))
            self.assertEqual(list(od.items()), [("a", 3), ("b", 4), ("c", 2)])
            od.move_to_end("a")
            od.update((k, 0) for k in "ca")
            self.assertEqual(list(od.items()), [("b", 4), ("c", 0), ("a", 0)])
            self.assertEqual(od.popitem(), ("a", 0))
            self.assertEqual(list(reversed(od)), ["c", "b"])


if __name__ == "__main__":
    unittest.main()
