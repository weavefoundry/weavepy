"""`min` and `max` with getter keys (`itemgetter`, `attrgetter`, and
`lambda kv: kv[i]`): the first extremum on ties, mixed key types that
can't compare, keys that are instances with their own ordering, missing
indexes and attributes, and dict items."""

import operator
import unittest

N = 300
g1 = operator.itemgetter(1)
gx = operator.attrgetter("x")


class P:
    def __init__(self, x, tag):
        self.x = x
        self.tag = tag


class Rev:
    calls = 0

    def __init__(self, v):
        self.v = v

    def __gt__(self, o):
        Rev.calls += 1
        return self.v < o.v

    def __lt__(self, o):
        Rev.calls += 1
        return self.v > o.v


class GetterKeyTest(unittest.TestCase):
    def test_dict_items(self):
        d = {"a": 3, "b": 1, "c": 5, "d": 5, "e": 0}
        for _ in range(N):
            self.assertEqual(max(d.items(), key=g1), ("c", 5))
            self.assertEqual(min(d.items(), key=g1), ("e", 0))
            self.assertEqual(max(d.items(), key=lambda kv: kv[1]), ("c", 5))
            self.assertEqual(min(d.items(), key=lambda kv: kv[-1]), ("e", 0))

    def test_ties_and_types(self):
        rows = [(1, 2.5), (2, 2.5), (3, True), (4, -1)]
        for _ in range(N):
            self.assertEqual(max(rows, key=g1), (1, 2.5))
            self.assertEqual(min(rows, key=g1), (4, -1))
            self.assertEqual(max([("a", "x"), ("b", "y"), ("c", "y")], key=g1), ("b", "y"))
            with self.assertRaises(TypeError):
                max([(1, 2), (2, "s")], key=g1)

    def test_attrgetter(self):
        ps = [P(3, "a"), P(7, "b"), P(7, "c"), P(-2, "d")]
        for _ in range(N):
            self.assertEqual(max(ps, key=gx).tag, "b")
            self.assertEqual(min(ps, key=gx).tag, "d")
            self.assertEqual(max(ps, key=lambda p: p.x).tag, "b")

    def test_instance_keys_compare_in_order(self):
        rows = [(0, Rev(1)), (1, Rev(5)), (2, Rev(0))]
        Rev.calls = 0
        for _ in range(N):
            self.assertEqual(max(rows, key=g1)[0], 2)
            self.assertEqual(min(rows, key=g1)[0], 1)
        self.assertEqual(Rev.calls, 4 * N)

    def test_errors(self):
        for _ in range(N // 3):
            with self.assertRaises(IndexError):
                max([(1, 2), (3,)], key=g1)
            with self.assertRaises(AttributeError):
                min([P(1, "a"), object()], key=gx)
            with self.assertRaises(TypeError):
                max([(1, 2), 5], key=g1)
            self.assertEqual(max([], key=g1, default="none"), "none")

    def test_lists_and_mutation_free(self):
        rows = [[1, 9], [2, 3], [3, 9]]
        for _ in range(N):
            self.assertIs(max(rows, key=g1), rows[0])
            self.assertIs(min(rows, key=g1), rows[1])

    def test_items_view_parts(self):
        g0 = operator.itemgetter(0)
        gm1 = operator.itemgetter(-1)
        gm2 = operator.itemgetter(-2)
        nan = float("nan")

        class D(dict):
            def items(self):
                return [("zz", 100)]

        for _ in range(N):
            d = {"b": 2, "a": 9, "c": 9, "d": -1}
            self.assertEqual(max(d.items(), key=g0), ("d", -1))
            self.assertEqual(min(d.items(), key=gm2), ("a", 9))
            self.assertEqual(max(d.items(), key=gm1), ("a", 9))
            self.assertEqual(min(d.items(), key=lambda kv: kv[1]), ("d", -1))
            self.assertEqual(max({1: True, 2: 1, 3: 0.5}.items(), key=g1), (1, True))
            self.assertEqual(max({1: 2**70, 2: 3}.items(), key=g1), (1, 2**70))
            self.assertEqual(max({1: nan, 2: 3.0}.items(), key=g1)[0], 1)
            self.assertEqual(max({1: 3.0, 2: nan, 3: 4.0}.items(), key=g1), (3, 4.0))
            with self.assertRaises(TypeError):
                max({1: "a", 2: 3}.items(), key=g1)
            self.assertEqual(max({}.items(), key=g1, default=None), None)
            with self.assertRaises(ValueError):
                min({}.items(), key=g1)
            sub = D(x=1, y=5)
            self.assertEqual(max(sub.items(), key=g1), ("zz", 100))
            self.assertEqual(max(dict.items(sub), key=g1), ("y", 5))
            with self.assertRaises(IndexError):
                max(d.items(), key=operator.itemgetter(2))


if __name__ == "__main__":
    unittest.main()
