"""`for x in map(f, xs)` over lists and tuples, once the code is hot,
for every kind of callback (a builtin, a type, a lambda, a getter, a
bound method, a class): the same results in the same order, errors
raised at the item that causes them with the earlier items taken, a
`StopIteration` from the callback ending the loop, and a source that
changes under the loop."""
import functools
import operator
import unittest

SIZES = (2, 300, 20000)


def mapped(n, f, xs):
    out = None
    for _ in range(n):
        out = []
        for x in map(f, xs):
            out.append(x)
    return out


def mapped_sum(n, f, xs):
    t = 0
    for _ in range(n):
        for x in map(f, xs):
            t += x
    return t


def mapped_until_error(n, f, xs, exc):
    """What a loop gets before `f` raises, and what the map gives after."""
    out = None
    for _ in range(n):
        got = []
        m = map(f, xs)
        try:
            for x in m:
                got.append(x)
        except exc as e:
            got.append(type(e).__name__)
        got.extend(m)
        out = got
    return out


class Doubler:
    def __init__(self):
        self.calls = 0

    def __call__(self, x):
        self.calls += 1
        return x * 2


class Box:
    __slots__ = ("v",)

    def __init__(self, v):
        self.v = v

    def get(self):
        return self.v


class Callbacks(unittest.TestCase):
    def test_builtin_functions(self):
        strs = ["", "a", "bcd", "four", "x" * 40]
        ints = [0, -3, 7, 2**70, -(2**65)]
        for n in SIZES:
            self.assertEqual(mapped(n, len, strs), [0, 1, 3, 4, 40])
            self.assertEqual(mapped(n, abs, ints), [0, 3, 7, 2**70, 2**65])
            self.assertEqual(mapped(n, len, ([1], (), "ab", {1: 2}, {3})), [1, 0, 2, 1, 1])
            self.assertEqual(mapped(n, repr, (1, "a", None)), ["1", "'a'", "None"])
            self.assertEqual(mapped(n, ord, "az"), [97, 122])
            self.assertEqual(mapped_sum(n, len, strs), n * 48)

    def test_types(self):
        for n in SIZES:
            self.assertEqual(mapped(n, str, [1, -2, 2**70]), ["1", "-2", str(2**70)])
            self.assertEqual(mapped(n, int, ["1", " 22 ", "-3", 4.9, True]), [1, 22, -3, 4, 1])
            self.assertEqual(mapped(n, float, [1, "2.5", True]), [1.0, 2.5, 1.0])
            self.assertEqual(mapped(n, bool, [0, 1, "", "a", [], [0], None]),
                             [False, True, False, True, False, True, False])
            self.assertEqual(mapped(n, tuple, ["ab", [1], ()]), [("a", "b"), (1,), ()])
            self.assertEqual(mapped(n, list, ((1, 2), "x")), [[1, 2], ["x"]])
            self.assertEqual(mapped(n, type, (1, "a", None)), [int, str, type(None)])

    def test_methods_read_off_their_type(self):
        for n in SIZES:
            self.assertEqual(mapped(n, str.upper, ["a", "Bc", ""]), ["A", "BC", ""])
            self.assertEqual(mapped(n, str.strip, [" a ", "b"]), ["a", "b"])
            self.assertEqual(mapped(n, dict.keys, [{}])[0].__class__.__name__, "dict_keys")

    def test_python_functions(self):
        def calls_out(x):
            return len(str(x)) + sum([x])

        for n in SIZES:
            self.assertEqual(mapped(n, lambda x: x + 1, [1, 2, 3]), [2, 3, 4])
            self.assertEqual(mapped(n, lambda x: x, ("a", None)), ["a", None])
            self.assertEqual(mapped(n, lambda p: p[1], [(1, 2), "xy"]), [2, "y"])
            self.assertEqual(mapped(n, calls_out, [5, 60]), [6, 62])

    def test_getters_and_partials(self):
        boxes = [Box(1), Box("two")]
        for n in SIZES:
            self.assertEqual(mapped(n, operator.itemgetter(1), [(1, 2), "xy", [5, 6]]),
                             [2, "y", 6])
            self.assertEqual(mapped(n, operator.attrgetter("v"), boxes), [1, "two"])
            self.assertEqual(mapped(n, operator.methodcaller("get"), boxes), [1, "two"])
            self.assertEqual(mapped(n, functools.partial(pow, 2), [1, 2, 3]), [2, 4, 8])
            self.assertEqual(mapped(n, Box.get, boxes), [1, "two"])

    def test_bound_methods(self):
        table = {"a": 1, "b": 2}
        for n in SIZES:
            self.assertEqual(mapped(n, table.get, ["a", "z", "b"]), [1, None, 2])
            self.assertEqual(mapped(n, "-".join, [("a", "b"), ["c"]]), ["a-b", "c"])
            sink = []
            self.assertEqual(mapped(2, sink.append, [1, 2]), [None, None])
            self.assertEqual(sink, [1, 2, 1, 2])

    def test_a_callable_instance_counts_its_calls(self):
        for n in SIZES:
            d = Doubler()
            self.assertEqual(mapped(n, d, [1, 2, 3]), [2, 4, 6])
            self.assertEqual(d.calls, 3 * n)

    def test_results_are_the_callbacks_own(self):
        objs = [object(), [1], "text" * 4]
        for n in SIZES:
            got = mapped(n, lambda x: x, objs)
            for a, b in zip(got, objs):
                self.assertIs(a, b)
            got = mapped(n, operator.itemgetter(0), [(o,) for o in objs])
            for a, b in zip(got, objs):
                self.assertIs(a, b)

    def test_one_site_many_callbacks(self):
        cases = (
            (len, ["a", "bc"], [1, 2]),
            (str, [1, 2], ["1", "2"]),
            (lambda x: x * 2, [1, 2], [2, 4]),
            (operator.itemgetter(0), ["ab", "cd"], ["a", "c"]),
            (Doubler(), (3,), [6]),
            (abs, (-1, 2.5), [1, 2.5]),
            ("x".join, ["ab"], ["axb"]),
            (functools.partial(operator.add, 1), [1], [2]),
        )

        def run(n, f, xs):
            out = None
            for _ in range(n):
                out = [x for x in map(f, xs)]
            return out

        for n in (2, 300, 3000):
            for f, xs, want in cases:
                self.assertEqual(run(n, f, xs), want)


class Errors(unittest.TestCase):
    def test_an_error_leaves_the_rest_of_the_source(self):
        for n in SIZES:
            self.assertEqual(
                mapped_until_error(n, int, ["1", "x", "3"], ValueError),
                [1, "ValueError", 3],
            )
            self.assertEqual(
                mapped_until_error(n, len, ["ab", 5, "c"], TypeError),
                [2, "TypeError", 1],
            )
            self.assertEqual(
                mapped_until_error(n, operator.itemgetter(1), ["ab", "c", "de"], IndexError),
                ["b", "IndexError", "e"],
            )
            self.assertEqual(
                mapped_until_error(n, lambda x: 1 // x, [1, 0, 2], ZeroDivisionError),
                [1, "ZeroDivisionError", 0],
            )

    def test_the_error_is_the_callbacks(self):
        def run(n):
            msg = None
            for _ in range(n):
                try:
                    for x in map(int, ["7", "seven"]):
                        pass
                except ValueError as e:
                    msg = str(e)
            return msg

        for n in SIZES:
            self.assertEqual(run(n), "invalid literal for int() with base 10: 'seven'")

    def test_stop_iteration_from_the_callback_ends_the_loop(self):
        def run(n):
            out = None
            for _ in range(n):
                its = [iter([1]), iter([]), iter([2])]
                out = []
                for x in map(next, its):
                    out.append(x)
            return out

        def raiser(x):
            if x == 2:
                raise StopIteration
            return x

        for n in SIZES:
            self.assertEqual(run(n), [1])
            self.assertEqual(mapped(n, raiser, [1, 2, 3]), [1])


class Sources(unittest.TestCase):
    def test_a_source_that_grows_under_its_loop(self):
        def run(n):
            out = None
            for _ in range(n):
                xs = ["a", "bb"]
                out = []
                for x in map(len, xs):
                    if len(xs) < 5:
                        xs.append("c" * (x + 2))
                    out.append(x)
            return out

        def run_callback_grows(n):
            out = None
            for _ in range(n):
                xs = [1, 2]

                def f(x, xs=xs):
                    if len(xs) < 5:
                        xs.append(x + 10)
                    return x

                out = [x for x in map(f, xs)]
            return out

        for n in SIZES:
            self.assertEqual(run(n), [1, 2, 3, 4, 5])
            self.assertEqual(run_callback_grows(n), [1, 2, 11, 12, 21])

    def test_a_shared_cursor_is_left_after_the_last_item_taken(self):
        def run(n):
            out = None
            for _ in range(n):
                it = iter(["a", "bb", "ccc", "dddd"])
                for x in map(len, it):
                    if x == 2:
                        break
                out = list(it)
            return out

        for n in SIZES:
            self.assertEqual(run(n), ["ccc", "dddd"])

    def test_a_kept_map_stays_exhausted(self):
        def run(n):
            out = None
            for _ in range(n):
                xs = ["a"]
                m = map(len, xs)
                for x in m:
                    pass
                xs.append("bb")
                out = next(m, "end")
            return out

        for n in SIZES:
            self.assertEqual(run(n), "end")

    def test_temporaries_and_other_sources(self):
        def gen():
            yield "g"
            yield "hh"

        for n in SIZES:
            self.assertEqual(mapped(n, len, ()), [])
            self.assertEqual(mapped(n, len, []), [])
            self.assertEqual(mapped(n, len, {"ab": 1, "c": 2}), [2, 1])
            self.assertEqual(mapped(n, abs, range(-2, 1)), [2, 1, 0])
            self.assertEqual(mapped(n, str.upper, "ab"), ["A", "B"])
        for n in (2, 300):
            # (One generator for every pass: only the first finds items.)
            self.assertEqual(mapped(n, len, gen()), [])
            out = None
            for _ in range(n):
                out = [x for x in map(len, gen())]
            self.assertEqual(out, [1, 2])


if __name__ == "__main__":
    unittest.main()
