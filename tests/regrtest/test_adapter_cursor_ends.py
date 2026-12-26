"""The ends of `map`, `filter`, `starmap` and `groupby` over plain cursors.

When the one source is a list's, tuple's, `str`'s, `bytes`' or range's
cursor at its end, and letting go of its sequence runs nothing, the
adapter's step reports the end natively. Each case runs hot and must
agree with CPython: the items, a source list that grows after the end
(an exhausted list iterator sees no later appends), adapters stepped again
after their end, sources holding records, sources whose items have
finalizers, and `sum` over arrays.
"""

import array
import itertools
import operator
import unittest

N = 500

deaths = []


class Loud:
    def __init__(self, k):
        self.k = k

    def __del__(self):
        deaths.append(self.k)


class AdapterCursorEndsTests(unittest.TestCase):
    def test_map_filter_starmap_items(self):
        pairs = [(1, 2), (3, 4), (5, 6)]

        def run():
            out = None
            for _ in range(N):
                out = (
                    list(map(abs, [-1, 2, -3])),
                    list(filter(None, (0, 1, "", "x"))),
                    list(itertools.starmap(operator.mul, pairs)),
                    list(itertools.starmap(operator.add, [(1, 2), (3, 4)])),
                    list(map(str.upper, "abc")),
                    list(filter(lambda b: b > 1, b"\x00\x01\x02\x03")),
                    list(map(operator.neg, range(3))),
                )
            return out

        self.assertEqual(
            run(),
            ([1, 2, 3], [1, "x"], [2, 12, 30], [3, 7], ["A", "B", "C"], [2, 3], [0, -1, -2]),
        )

    def test_exhausted_list_sees_no_appends(self):
        def run():
            out = None
            for _ in range(N):
                xs = [(1, 2), (3, 4)]
                m = itertools.starmap(operator.add, xs)
                first = list(m)
                xs.append((5, 6))
                f_src = [1, 0, 2]
                f = filter(None, f_src)
                ffirst = list(f)
                f_src.append(3)
                out = (first, list(m), next(m, "end"), ffirst, list(f))
            return out

        self.assertEqual(run(), ([3, 7], [], "end", [1, 2], []))

    def test_groupby_ends(self):
        def run():
            out = None
            for _ in range(N):
                out = []
                for k, g in itertools.groupby("aabbbc"):
                    out.append((k, list(g)))
                out.append([(k, len(list(g))) for k, g in itertools.groupby((1, 1, 2))])
                out.append([k for k, _ in itertools.groupby(b"xxyz")])
                out.append([k for k, _ in itertools.groupby([])])
            return out

        self.assertEqual(
            run(),
            [
                ("a", ["a", "a"]),
                ("b", ["b", "b", "b"]),
                ("c", ["c"]),
                [(1, 2), (2, 1)],
                [120, 121, 122],
                [],
            ],
        )

    def test_groupby_grouper_after_end(self):
        def run():
            out = None
            for _ in range(N):
                gb = itertools.groupby("aab")
                k1, g1 = next(gb)
                k2, g2 = next(gb)
                out = (k1, list(g1), k2, list(g2), next(gb, "end"), list(g2), next(gb, "end"))
            return out

        self.assertEqual(run(), ("a", [], "b", ["b"], "end", [], "end"))

    def test_loud_items_die_when_cpython_frees_them(self):
        def run():
            seen = []
            for i in range(N):
                del deaths[:]
                xs = [Loud(1), Loud(2)]
                m = map(operator.attrgetter("k"), xs)
                del xs
                seen = list(m)
                after_end = list(deaths)
                del m
                seen.append(after_end)
                seen.append(sorted(deaths))
            return seen

        self.assertEqual(run(), [1, 2, [2, 1], [1, 2]])

    def test_records_with_loud_fields(self):
        def run():
            out = None
            for _ in range(N):
                del deaths[:]
                rows = [(Loud(1), 2), (Loud(3), 4)]
                m = itertools.starmap(lambda a, b: a.k + b, rows)
                del rows
                out = (list(m), sorted(deaths))
            return out

        self.assertEqual(run(), ([3, 7], [1, 3]))

    def test_array_sum(self):
        cases = [
            array.array("i", range(20)),
            array.array("b", [-5, 3, 7]),
            array.array("H", [65535, 1]),
            array.array("q", [2**62, 2**62]),
            array.array("Q", [2**63, 1]),
            array.array("d", [0.1] * 10),
            array.array("f", [0.5, 0.25]),
        ]

        def run():
            out = None
            for _ in range(N):
                out = [sum(a) for a in cases]
                out.append(sum(cases[0], 100))
                out.append(sum(cases[1], 0.5))
                out.append(sum(array.array("i")))
            return out

        expected = [sum(list(a)) for a in cases]
        expected += [sum(range(20)) + 100, 5.5, 0]
        self.assertEqual(run(), expected)

    def test_array_subclass_sum(self):
        class A(array.array):
            def __iter__(self):
                return iter([1, 2, 3])

        a = A("i", [10, 20])

        def run():
            out = None
            for _ in range(N):
                out = sum(a)
            return out

        self.assertEqual(run(), 6)


if __name__ == "__main__":
    unittest.main()
