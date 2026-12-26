"""all(), any(), sum(), min() and max() over callbacks, and loops that
unpack pairs of pairs.

Each function runs enough times to be compiled, and the shapes that run
no code are mixed with ones that raise, stop early, or change what they
read."""

import collections
import functools
import unittest


class Num:
    def __init__(self, v):
        self.v = v

    def big(self, n=3):
        return self.v > n


def over(fn, times=150):
    out = None
    for _ in range(times):
        out = fn()
    return out


class Folds(unittest.TestCase):
    def test_folds_over_map(self):
        xs = list(range(16))
        ns = [Num(i) for i in xs]
        self.assertTrue(over(lambda: all(map(lambda x: x >= 0, xs))))
        self.assertFalse(over(lambda: all(map(lambda x: x < 9, xs))))
        self.assertTrue(over(lambda: any(map(lambda x: x == 9, xs))))
        self.assertFalse(over(lambda: any(map(lambda x: x == 99, xs))))
        self.assertEqual(over(lambda: sum(map(lambda x: x * x, xs))), 1240)
        self.assertEqual(over(lambda: sum(map(lambda p: p.v, ns))), 120)
        self.assertEqual(over(lambda: sum(map(lambda p: p.v, ns), 5)), 125)
        self.assertTrue(over(lambda: all(map(lambda x: isinstance(x, int), xs))))
        self.assertTrue(over(lambda: any(map(Num.big, ns))))
        self.assertTrue(over(lambda: all(map(lambda x: x, []))))
        self.assertEqual(over(lambda: sum(map(lambda x: x, []))), 0)

    def test_answers_that_are_not_plain(self):
        class Truth:
            calls = 0

            def __init__(self, v):
                self.v = v

            def __bool__(self):
                Truth.calls += 1
                return self.v

        ts = [Truth(True), Truth(True), Truth(False), Truth(True)]
        f = lambda t: t
        for _ in range(150):
            Truth.calls = 0
            self.assertFalse(all(map(f, ts)))
            self.assertEqual(Truth.calls, 3)
        self.assertTrue(over(lambda: all(map(f, ["a", [1], (2,), {3: 4}]))))
        self.assertFalse(over(lambda: any(map(f, ["", [], (), {}, 0.0, None]))))
        self.assertEqual(over(lambda: sum(map(f, [1, 2.5, True]))), 4.5)
        self.assertEqual(over(lambda: sum(map(f, [1 << 70, 1]))), (1 << 70) + 1)
        big = (1 << 62) + 1
        self.assertEqual(over(lambda: sum(map(f, [big, big, big]))), 3 * big)

    def test_errors_come_from_their_item(self):
        seen = []

        def f(x):
            return 10 // x

        def note(x):
            seen.append(x)
            return x

        for _ in range(150):
            with self.assertRaises(ZeroDivisionError):
                all(map(f, [1, 2, 0, 3]))
            with self.assertRaises(ZeroDivisionError):
                sum(map(f, [1, 2, 0, 3]))
            with self.assertRaises(TypeError):
                sum(map(lambda x: x, [1, "a"]))
        it = iter([1, 2, 0, 3])
        with self.assertRaises(ZeroDivisionError):
            sum(map(f, it))
        self.assertEqual(list(it), [3])
        for _ in range(150):
            seen.clear()
            self.assertTrue(any(map(note, [0, 0, 5, 6])))
            self.assertEqual(seen, [0, 0, 5])

    def test_what_is_left_of_a_source(self):
        f = lambda x: x < 3
        for _ in range(150):
            it = iter([1, 2, 3, 4, 5])
            self.assertFalse(all(map(f, it)))
            self.assertEqual(list(it), [4, 5])
            m = map(f, [1, 5, 1, 5])
            self.assertFalse(all(m))
            self.assertEqual(list(m), [True, False])
            self.assertTrue(all(m))
            it = iter([1, 2, 3])
            self.assertEqual(sum(map(lambda x: x, it)), 6)
            self.assertEqual(list(it), [])
            it = iter([1, 2, 1, 2, 1])
            # Both of the map's sources are one iterator.
            self.assertEqual(sum(map(lambda a, b: a * b, it, it)), 4)

    def test_a_source_that_grows(self):
        def f(x):
            return x

        for _ in range(100):
            xs = [1, 2, 3]
            m = map(f, xs)
            self.assertEqual(next(m), 1)
            xs.append(4)
            self.assertEqual(sum(m), 9)
            xs.append(5)
            self.assertEqual(sum(m), 0)

    def test_rebound_and_wrapped(self):
        class A:
            def ok(self):
                return True

        items = [A() for _ in range(5)]
        f = lambda a: a.ok()
        self.assertTrue(over(lambda: all(map(f, items))))
        A.ok = lambda self: False
        self.assertFalse(over(lambda: all(map(f, items))))
        items[0].ok = lambda: True
        self.assertTrue(over(lambda: any(map(f, items))))

        class Meta(type):
            def __instancecheck__(cls, x):
                return x == 2

        class Two(metaclass=Meta):
            pass

        g = lambda x: isinstance(x, Two)
        self.assertTrue(over(lambda: any(map(g, [1, 2, 3]))))
        self.assertFalse(over(lambda: any(map(g, [1, 3]))))
        self.assertTrue(over(lambda: all(map(lambda x: isinstance(x, (int, str)), [1, "a"]))))
        p = functools.partial(lambda n, x: x > n, 2)
        self.assertTrue(over(lambda: any(map(p, [1, 2, 3]))))

    def test_filters(self):
        xs = list(range(10))
        self.assertEqual(over(lambda: list(filter(lambda x: x % 3 == 0, xs))), [0, 3, 6, 9])
        self.assertEqual(over(lambda: list(filter(None, [0, 1, "", "a", [], None]))), [1, "a"])
        self.assertEqual(over(lambda: list(filter(lambda x: x, []))), [])
        self.assertEqual(over(lambda: sum(filter(lambda x: x > 7, xs))), 17)
        for _ in range(150):
            it = iter([1, 0, 2])
            with self.assertRaises(ZeroDivisionError):
                list(filter(lambda x: 1 // x, it))
            self.assertEqual(list(it), [2])
        for _ in range(100):
            it = iter(xs)
            got = filter(lambda x: x > 4, it)
            self.assertEqual(next(got), 5)
            self.assertEqual(next(it), 6)
            self.assertEqual(list(got), [7, 8, 9])


class Extremes(unittest.TestCase):
    def test_keys_over_dictionaries(self):
        pairs = {("a", 1): 3, ("b", 2): 5, ("c", 3): 5, ("d", 4): 1}
        for make in (
            dict,
            collections.Counter,
            collections.OrderedDict,
            lambda d: collections.defaultdict(int, d),
            type("Sub", (dict,), {}),
        ):
            d = make(pairs)
            ks = list(d)
            self.assertEqual(over(lambda: max(d, key=d.get)), ("b", 2))
            self.assertEqual(over(lambda: min(d, key=d.get)), ("d", 4))
            self.assertEqual(over(lambda: max(ks, key=lambda p: d[p])), ("b", 2))
            self.assertEqual(over(lambda: max(ks, key=lambda p: (d[p], p))), ("c", 3))
            self.assertEqual(over(lambda: max(d, key=d.__getitem__)), ("b", 2))
            self.assertEqual(
                over(lambda: sorted(ks, key=lambda p: (-d[p], p)))[0], ("b", 2)
            )

    def test_methods_of_its_own(self):
        class Neg(dict):
            def __getitem__(self, k):
                return -dict.__getitem__(self, k)

            def get(self, k, default=None):
                return -dict.get(self, k, default)

        class Miss(dict):
            def __missing__(self, k):
                return 100

        class Back(dict):
            def __iter__(self):
                return iter(["z"])

        n = Neg(a=1, b=2)
        self.assertEqual(over(lambda: max(n, key=n.get)), "a")
        self.assertEqual(over(lambda: max(n, key=lambda k: n[k])), "a")
        m = Miss(a=1)
        self.assertEqual(over(lambda: max(["a", "q"], key=lambda k: m[k])), "q")
        self.assertEqual(over(lambda: max(["a", "q"], key=m.__getitem__)), "q")
        b = Back(a=1)
        self.assertEqual(over(lambda: max(b, key=lambda k: k)), "z")
        with self.assertRaises(KeyError):
            max(["a", "q"], key={"a": 1}.__getitem__)

    def test_keys_of_every_kind(self):
        d = {1: "one", 2.5: "float", True: "bool", None: "none", (1, 2): "pair"}
        look = lambda k: d[k]
        for _ in range(150):
            self.assertEqual([look(k) for k in (1, 2.5, 1.0, None, (1, 2))],
                             ["bool", "float", "bool", "none", "pair"])
        for bad, error in ((3, KeyError), ([], TypeError), ((1, []), TypeError)):
            with self.assertRaises(error):
                max([1, bad], key=look)

    def test_tuples(self):
        ts = [(3, "a"), (1, "b"), (1, "a"), (3, "b")]
        self.assertEqual(over(lambda: min(ts)), (1, "a"))
        self.assertEqual(over(lambda: max(ts)), (3, "b"))
        nan = float("nan")
        self.assertIs(over(lambda: min([(nan, 1), (nan, 2)]))[0], nan)
        first, second = (1, 2), (1, 2.0)
        self.assertIs(over(lambda: min([first, second])), first)
        self.assertIs(over(lambda: max([first, second])), first)
        with self.assertRaises(TypeError):
            min([(1, 2), (1, "a")])
        with self.assertRaises(TypeError):
            min([(1, 2), [1, 2]])

        class Odd:
            def __init__(self, v):
                self.v = v

            def __eq__(self, other):
                return self.v == other.v

            def __lt__(self, other):
                return self.v > other.v

        a, b = (Odd(1),), (Odd(2),)
        self.assertIs(over(lambda: min([a, b])), b)
        self.assertEqual(max(set([3, 1, 2]), key=lambda x: -x), 1)
        self.assertEqual(max([], key=lambda x: x, default=7), 7)


class Unpacking(unittest.TestCase):
    def test_shapes(self):
        ab = [(1, "x"), (2, "y"), (3, "z")]

        def outer_first():
            out = []
            for i, (a, b) in enumerate(ab):
                out.append((i, a, b))
            return out

        def outer_last():
            out = []
            for (a, b), i in {(1, 2): 3, (4, 5): 6}.items():
                out.append((a, b, i))
            return out

        def three():
            out = []
            for i, (a, b, c) in enumerate([(1, 2, 3), [4, 5, 6], "xyz"]):
                out.append((i, a, b, c))
            return out

        def zipped():
            out = []
            for i, (a, b) in enumerate(zip(ab, ab[1:])):
                out.append((i, a[0], b[1]))
            return out

        def pairs():
            return [a + b for a, b in zip([1, 2, 3], [1, 2, 3][1:])]

        self.assertEqual(over(outer_first), [(0, 1, "x"), (1, 2, "y"), (2, 3, "z")])
        self.assertEqual(over(outer_last), [(1, 2, 3), (4, 5, 6)])
        self.assertEqual(
            over(three), [(0, 1, 2, 3), (1, 4, 5, 6), (2, "x", "y", "z")]
        )
        self.assertEqual(over(zipped), [(0, 1, "y"), (1, 2, "z")])
        self.assertEqual(over(pairs), [3, 5])

    def test_wrong_lengths(self):
        def go(rows):
            seen = []
            try:
                for i, (a, b) in enumerate(rows):
                    seen.append((i, a, b))
            except (TypeError, ValueError) as e:
                return seen, i, type(e).__name__, str(e)
            return seen

        good = [(1, 2)] * 4
        for _ in range(150):
            self.assertEqual(len(go(good)), 4)
        for _ in range(100):
            seen, i, name, text = go([(1, 2), (1, 2, 3)])
            # (The index is unpacked before the pair is.)
            self.assertEqual((seen, i, name), ([(0, 1, 2)], 1, "ValueError"))
            self.assertIn("too many values to unpack", text)
            seen, i, name, text = go([(1, 2), (1,)])
            self.assertEqual((seen, i, name), ([(0, 1, 2)], 1, "ValueError"))
            self.assertIn("not enough values to unpack", text)
            self.assertEqual(go([(1, 2), 5])[2], "TypeError")

    def test_cells_and_globals(self):
        def cells():
            fs = []
            for i, (a, b) in enumerate([(1, 2), (3, 4)]):
                fs.append(lambda: (i, a, b))
            return [f() for f in fs]

        def same_name():
            for x, (x, x) in enumerate([(1, 2), (3, 4)]):
                pass
            return x

        def swapped():
            a = b = i = 0
            for (b, a), i in {(1, 2): 3}.items():
                pass
            return a, b, i

        self.assertEqual(over(cells), [(1, 3, 4), (1, 3, 4)])
        self.assertEqual(over(same_name), 4)
        self.assertEqual(over(swapped), (2, 1, 3))

    def test_old_values_are_released_in_order(self):
        log = []

        class Loud:
            def __init__(self, name):
                self.name = name

            def __del__(self):
                log.append(self.name)

        def go():
            for i, (a, b) in enumerate([[Loud("a0"), Loud("b0")], (1, 2)]):
                log.append(i)
            return i

        for _ in range(100):
            log.clear()
            go()
            self.assertEqual(sorted(map(str, log)), ["0", "1", "a0", "b0"])

        def held():
            rows = [(Loud("p"), Loud("q"))]
            for i, (a, b) in enumerate(rows):
                rows.clear()
                log.append("body")
            log.append("after")
            del a
            log.append("then")
            del b

        for _ in range(100):
            log.clear()
            held()
            self.assertEqual(log, ["body", "after", "p", "then", "q"])

    def test_a_dictionary_changed_in_the_loop(self):
        def go(d, k):
            for (a, b), c in d.items():
                if a == 1:
                    d[k] = 1
            return c

        for _ in range(100):
            self.assertEqual(go({(1, 1): 1, (2, 2): 2}, (2, 2)), 1)
            with self.assertRaises(RuntimeError):
                go({(1, 1): 1, (2, 2): 2}, (9, 9))

    def test_zips_that_end_early(self):
        for _ in range(100):
            it = iter([1, 2, 3, 4, 5])
            self.assertEqual([(a, b) for a, b in zip(it, it)], [(1, 2), (3, 4)])
            self.assertEqual(list(it), [])
            it = iter([1, 2, 3])
            # The first source gives up an item when the second has ended.
            self.assertEqual([a + b for a, b in zip(it, [10])], [11])
            self.assertEqual(list(it), [3])
            it = iter([1, 2, 3])
            self.assertEqual([a + b for a, b in zip([10], it)], [11])
            self.assertEqual(list(it), [2, 3])
            z = zip([1, 2, 3], [1, 2])
            self.assertEqual(len([0 for a, b in z]), 2)
            self.assertEqual(list(z), [])
            with self.assertRaises(ValueError):
                for a, b in zip([1, 2, 3], [1, 2], strict=True):
                    pass
            with self.assertRaises(ValueError):
                for a, b in zip([1, 2], [1, 2, 3], strict=True):
                    pass

    def test_default_dictionaries(self):
        class Own(collections.defaultdict):
            def __missing__(self, k):
                self[k] = v = [k]
                return v

        class Read(collections.defaultdict):
            def __getitem__(self, k):
                return "read"

        def boom():
            raise LookupError("factory")

        def count(d, ks):
            for k in ks:
                d[k] += 1
            return dict(d)

        def group(d, ks):
            for i, k in enumerate(ks):
                d[k].append(i)
            return dict(d)

        ks = [(1, 2), (3, 4), (1, 2)]
        for _ in range(100):
            self.assertEqual(
                count(collections.defaultdict(int), ks), {(1, 2): 2, (3, 4): 1}
            )
            self.assertEqual(
                group(collections.defaultdict(list), ks), {(1, 2): [0, 2], (3, 4): [1]}
            )
            self.assertEqual(group(Own(int), ["a"]), {"a": ["a", 0]})
            self.assertEqual(Read(int)["x"], "read")
            with self.assertRaises(LookupError):
                collections.defaultdict(boom)["x"]
            with self.assertRaises(KeyError):
                collections.defaultdict(None)["x"]
            with self.assertRaises(TypeError):
                collections.defaultdict(int)[[]]


if __name__ == "__main__":
    unittest.main()
