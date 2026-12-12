"""Slices of a list a global holds (`XS[::-1]`), set algebra over keys of
mixed kinds (`1`, `True`, `1.0`, NaN), and `dict()` of a generator of
two-item lists (`p.split("=")`): results, copies independent of their
source, errors with CPython's wording, in loops long enough for every
tier."""

import unittest

N = 3000
XS = [5, 3, 8, 1, 9, 2]


def fresh():
    return [1, 2, 3]


class GlobalListSlices(unittest.TestCase):
    def test_slices(self):
        for _ in range(N):
            self.assertEqual(XS[::-1], [2, 9, 1, 8, 3, 5])
            self.assertEqual(XS[1:-1:2], [3, 1])
            self.assertEqual(XS[::-2], [2, 1, 3])
            self.assertEqual(XS[10:], [])
            self.assertEqual(fresh()[::-1], [3, 2, 1])

    def test_copy_is_independent(self):
        global XS
        for _ in range(N):
            r = XS[::-1]
            r.append(0)
            self.assertEqual(len(XS), 6)
        saved = XS
        try:
            XS = [1, 2]
            self.assertEqual(XS[::-1], [2, 1])
        finally:
            XS = saved

    def test_heap_items(self):
        global OBJS
        OBJS = [object(), object()]
        for _ in range(N):
            r = OBJS[::-1]
            self.assertIs(r[0], OBJS[1])


class SetAlgebraMixedKinds(unittest.TestCase):
    def test_numeric_kinds(self):
        for _ in range(N):
            self.assertEqual({1, 2} & {True, 2.0}, {1, 2})
            self.assertEqual({1} - {True}, set())
            self.assertEqual({1.5, "a"} | {"a"}, {1.5, "a"})
            self.assertEqual({1, 2, 3} - {2}, {1, 3})
            self.assertEqual({"a", "b"} & {"b", "c"}, {"b"})
            self.assertTrue({1, 2} <= {1.0, 2, 3})
            self.assertTrue({0}.isdisjoint({False}) is False)

    def test_nan_by_identity(self):
        n = float("nan")
        for _ in range(N):
            self.assertEqual(len({n} & {n}), 1)
            self.assertEqual(len({float("nan")} & {float("nan")}), 0)
            self.assertEqual(len({n} - {float("nan")}), 1)


class DictOfListPairs(unittest.TestCase):
    def test_pairs(self):
        line = "a=1;b=2;c=3"
        for _ in range(N):
            d = dict(p.split("=") for p in line.split(";"))
            self.assertEqual(d, {"a": "1", "b": "2", "c": "3"})
            self.assertEqual(dict([k, v] for k, v in [(1, 2)]), {1: 2})

    def test_errors(self):
        for _ in range(N):
            with self.assertRaisesRegex(
                ValueError,
                r"dictionary update sequence element #1 has length 3; 2 is required",
            ):
                dict(x for x in (["a", 1], ["b", 2, 3]))
            with self.assertRaises(TypeError):
                dict(x for x in ([["k"], 1],))


if __name__ == "__main__":
    unittest.main()
