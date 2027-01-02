"""list() and tuple() of adapters over range and str cursors.

pairwise over a range's cursor, enumerate over a str's or list's
cursor, zip with range and str sources, and the adapters the type call
drains whole, each checked against stepping, partial consumption, the
cursor left behind, counts near the machine's end, and finalizers.
"""

import gc
import itertools
import sys
import unittest


class Tracked:
    deaths = []

    def __init__(self, tag):
        self.tag = tag

    def __del__(self):
        Tracked.deaths.append(self.tag)


def stepped(it):
    out = []
    for x in it:
        out.append(x)
    return out


class PairwiseRange(unittest.TestCase):
    def test_shapes(self):
        for r in (range(10), range(0), range(1), range(2), range(3, 20, 4),
                  range(10, 0, -3), range(-5, 5), range(5, 5)):
            for _ in range(60):
                self.assertEqual(list(itertools.pairwise(r)),
                                 stepped(itertools.pairwise(r)))
                self.assertEqual(tuple(itertools.pairwise(r)),
                                 tuple(stepped(itertools.pairwise(r))))

    def test_partly_consumed(self):
        for _ in range(60):
            p = itertools.pairwise(range(8))
            self.assertEqual(next(p), (0, 1))
            self.assertEqual(list(p), [(1, 2), (2, 3), (3, 4), (4, 5),
                                       (5, 6), (6, 7)])
            self.assertEqual(list(p), [])

    def test_shared_cursor(self):
        for _ in range(60):
            it = iter(range(6))
            next(it)
            p = itertools.pairwise(it)
            self.assertEqual(list(p), [(1, 2), (2, 3), (3, 4), (4, 5)])
            self.assertEqual(list(it), [])

    def test_extreme_bounds(self):
        big = sys.maxsize
        for r in (range(big - 4, big), range(-big - 1, -big + 3),
                  range(big - 1, big - 10, -2)):
            for _ in range(30):
                self.assertEqual(list(itertools.pairwise(r)),
                                 stepped(itertools.pairwise(r)))

    def test_batched_range(self):
        for _ in range(60):
            self.assertEqual(list(itertools.batched(range(7), 3)),
                             [(0, 1, 2), (3, 4, 5), (6,)])


class EnumerateCursors(unittest.TestCase):
    def test_str(self):
        for s in ("", "a", "abcdef", "h\u00e9llo w\u00f6rld", "\U0001f600x\u4e2d"):
            for start in (0, 1, -3, 100):
                for _ in range(40):
                    self.assertEqual(list(enumerate(s, start)),
                                     stepped(enumerate(s, start)))
                    self.assertEqual(tuple(enumerate(s, start)),
                                     tuple(stepped(enumerate(s, start))))

    def test_list_tuple_range(self):
        xs = [1, "two", 3.0, None, (5,)]
        for src in (xs, tuple(xs), range(4), range(9, 0, -2)):
            for _ in range(40):
                self.assertEqual(list(enumerate(src, 7)),
                                 stepped(enumerate(src, 7)))

    def test_partly_consumed_and_after(self):
        for _ in range(60):
            e = enumerate("abcd", 1)
            self.assertEqual(next(e), (1, "a"))
            self.assertEqual(list(e), [(2, "b"), (3, "c"), (4, "d")])
            self.assertEqual(list(e), [])
            self.assertRaises(StopIteration, next, e)

    def test_shared_cursor_advances(self):
        for _ in range(60):
            it = iter([10, 20, 30, 40])
            next(it)
            e = enumerate(it)
            self.assertEqual(list(e), [(0, 20), (1, 30), (2, 40)])
            self.assertEqual(list(it), [])

    def test_count_near_the_end(self):
        top = sys.maxsize
        for _ in range(30):
            got = list(enumerate("abc", top - 1))
            self.assertEqual(got, [(top - 1, "a"), (top, "b"), (top + 1, "c")])
            got = list(enumerate([1, 2], top + 5))
            self.assertEqual(got, [(top + 5, 1), (top + 6, 2)])

    def test_reduce_after_drain(self):
        for _ in range(30):
            e = enumerate([1, 2, 3], 4)
            list(e)
            self.assertEqual(list(e), [])
            self.assertEqual(next(e, "end"), "end")

    def test_items_die_once(self):
        Tracked.deaths.clear()
        for k in range(40):
            got = list(enumerate([Tracked(k)]))
            self.assertEqual(got[0][1].tag, k)
            del got
        gc.collect()
        self.assertEqual(sorted(Tracked.deaths), list(range(40)))


class ZipRangeText(unittest.TestCase):
    def test_shapes(self):
        xs = [1, 2, 3, 4, 5]
        cases = [
            (xs, "abc"), ("abc", xs), (range(4), xs), (xs, range(10)),
            (range(3), "h\u00e9llo"), ("", xs), (range(0), "abc"),
            (xs, "abcde", range(5)), (range(2, 20, 3), tuple(xs)),
        ]
        for srcs in cases:
            for _ in range(40):
                self.assertEqual(list(zip(*srcs)), stepped(zip(*srcs)))
                self.assertEqual(tuple(zip(*srcs)), tuple(stepped(zip(*srcs))))
                self.assertEqual(dict(zip(srcs[0], srcs[1])),
                                 dict(stepped(zip(srcs[0], srcs[1]))))

    def test_cursors_left_behind(self):
        for _ in range(60):
            a = iter(range(10))
            b = iter("abc")
            self.assertEqual(list(zip(a, b)), [(0, "a"), (1, "b"), (2, "c")])
            # The first source gave one more item, which the end dropped.
            self.assertEqual(next(a), 4)
            a = iter("xyz")
            b = iter(range(5))
            self.assertEqual(list(zip(a, b)), [("x", 0), ("y", 1), ("z", 2)])
            self.assertEqual(next(b), 3)

    def test_strict(self):
        for _ in range(40):
            self.assertEqual(list(zip(range(3), "abc", strict=True)),
                             [(0, "a"), (1, "b"), (2, "c")])
            with self.assertRaises(ValueError):
                list(zip(range(3), "ab", strict=True))
            with self.assertRaises(ValueError):
                list(zip("abc", range(4), strict=True))

    def test_same_cursor_twice(self):
        for _ in range(40):
            it = iter(range(6))
            self.assertEqual(list(zip(it, it)), [(0, 1), (2, 3), (4, 5)])
            it = iter("abcd")
            self.assertEqual(list(zip(it, it)), [("a", "b"), ("c", "d")])


class MapOfRows(unittest.TestCase):
    def test_transpose(self):
        m = [[(i * j) % 7 for j in range(5)] for i in range(4)]
        want = [[row[j] for row in m] for j in range(5)]
        for _ in range(60):
            got = list(map(list, zip(*m)))
            self.assertEqual(got, want)
            self.assertTrue(all(type(r) is list for r in got))
            got[0].append("x")
            self.assertEqual(m[0][0], 0)
            self.assertEqual(tuple(map(tuple, zip(*m))),
                             tuple(tuple(r) for r in want))
            self.assertEqual(list(map(tuple, zip(*m))),
                             [tuple(r) for r in want])

    def test_other_row_sources(self):
        for _ in range(60):
            self.assertEqual(list(map(list, itertools.pairwise("abcd"))),
                             [["a", "b"], ["b", "c"], ["c", "d"]])
            self.assertEqual(list(map(list, itertools.product("ab", "xy"))),
                             [["a", "x"], ["a", "y"], ["b", "x"], ["b", "y"]])
            self.assertEqual(list(map(list, itertools.batched(range(5), 2))),
                             [[0, 1], [2, 3], [4]])
            self.assertEqual(list(map(list, zip(range(3), "abc", {7: 0, 8: 0, 9: 0}))),
                             [[0, "a", 7], [1, "b", 8], [2, "c", 9]])

    def test_partly_consumed_and_after(self):
        for _ in range(60):
            m = map(list, zip([1, 2, 3], "abc"))
            self.assertEqual(next(m), [1, "a"])
            self.assertEqual(list(m), [[2, "b"], [3, "c"]])
            self.assertEqual(list(m), [])

    def test_rows_of_heap_items_die_once(self):
        Tracked.deaths.clear()
        for k in range(30):
            cols = list(map(list, zip([Tracked(k)], [Tracked(k + 100)])))
            self.assertEqual(cols[0][0].tag, k)
            del cols
        gc.collect()
        self.assertEqual(sorted(Tracked.deaths),
                         list(range(30)) + list(range(100, 130)))

    def test_rows_are_tracked(self):
        for _ in range(30):
            rows = list(map(list, zip([1, 2], [3, 4])))
            rows[0].append(rows)
            del rows
        gc.collect()


class StrPredicateFilters(unittest.TestCase):
    WORDS = ["alpha", "12", "beta", "7", "3x", "", " ", "\u0663", "Ab", "AB"]

    def test_each_predicate(self):
        for name in ("isdigit", "isalpha", "isalnum", "isspace", "isupper",
                     "islower", "isdecimal", "isnumeric", "isidentifier",
                     "istitle", "isascii", "isprintable"):
            pred = getattr(str, name)
            want = [w for w in self.WORDS if pred(w)]
            for _ in range(30):
                self.assertEqual(list(filter(pred, self.WORDS)), want, name)
                self.assertEqual(tuple(filter(pred, tuple(self.WORDS))),
                                 tuple(want), name)

    def test_non_str_item_raises(self):
        for _ in range(30):
            with self.assertRaises(TypeError):
                list(filter(str.isdigit, ["1", 2, "3"]))

    def test_str_subclass_items(self):
        class S(str):
            def isdigit(self):
                return True
        items = ["1", S("x"), "y"]
        for _ in range(30):
            self.assertEqual(list(filter(str.isdigit, items)), ["1"])

    def test_partly_consumed(self):
        for _ in range(30):
            f = filter(str.isalpha, ["a", "1", "b", "2", "c"])
            self.assertEqual(next(f), "a")
            self.assertEqual(list(f), ["b", "c"])
            self.assertEqual(list(f), [])


class EnumerateReversed(unittest.TestCase):
    def test_pairs(self):
        xs = [3, "a", None, 4.5, (1,)]
        want = list(zip(range(5), xs[::-1]))
        for _ in range(60):
            self.assertEqual([(i, x) for i, x in enumerate(reversed(xs))], want)
            self.assertEqual(list(enumerate(reversed(xs), 10)),
                             [(i + 10, x) for i, x in want])

    def test_list_shrinks_while_walking(self):
        for _ in range(40):
            xs = list(range(6))
            seen = []
            for i, x in enumerate(reversed(xs)):
                seen.append((i, x))
                if x == 4:
                    del xs[2:]
            self.assertEqual(seen, [(0, 5), (1, 4)])

    def test_list_subclass(self):
        class L(list):
            pass
        for _ in range(40):
            self.assertEqual(list(enumerate(reversed(L([1, 2, 3])))),
                             [(0, 3), (1, 2), (2, 1)])


class DictOfZip(unittest.TestCase):
    def test_views(self):
        d = {"k%d" % i: i * 3 for i in range(12)}
        for _ in range(60):
            self.assertEqual(dict(zip(d.values(), d.keys())),
                             {v: k for k, v in d.items()})
            self.assertEqual(dict(zip(d, range(100))),
                             {k: i for i, k in enumerate(d)})
            self.assertEqual(dict(zip("abc", d.values())),
                             {"a": 0, "b": 3, "c": 6})

    def test_cursors_left_behind(self):
        for _ in range(40):
            a = iter([1, 2, 3, 4])
            b = iter("xy")
            self.assertEqual(dict(zip(a, b)), {1: "x", 2: "y"})
            self.assertEqual(next(a), 4)

    def test_dict_changed_size(self):
        d = {1: 1, 2: 2}
        for _ in range(20):
            it = iter(d)
            next(it)
            d[3] = 3
            with self.assertRaises(RuntimeError):
                dict(zip(it, "abc"))
            del d[3]

    def test_unhashable_key(self):
        for _ in range(20):
            with self.assertRaises(TypeError):
                dict(zip([[1], [2]], "ab"))


class TypeCallDrains(unittest.TestCase):
    def test_chain_from_iterable(self):
        rows = [[1, 2], [3], [], (4, 5)]
        for _ in range(60):
            self.assertEqual(list(itertools.chain.from_iterable(rows)),
                             [1, 2, 3, 4, 5])
            self.assertEqual(tuple(itertools.chain(rows[0], "ab")),
                             (1, 2, "a", "b"))

    def test_islice_and_product(self):
        xs = list(range(10))
        for _ in range(60):
            self.assertEqual(list(itertools.islice(xs, 2, 8, 2)), [2, 4, 6])
            self.assertEqual(tuple(itertools.product("ab", repeat=2)),
                             (("a", "a"), ("a", "b"), ("b", "a"), ("b", "b")))

    def test_in_a_function_that_catches(self):
        def f(rows):
            try:
                return list(itertools.chain.from_iterable(rows))
            except TypeError:
                return None
        for _ in range(60):
            self.assertEqual(f([[1], [2, 3]]), [1, 2, 3])
            self.assertIsNone(f([[1], 2]))


if __name__ == "__main__":
    unittest.main()
