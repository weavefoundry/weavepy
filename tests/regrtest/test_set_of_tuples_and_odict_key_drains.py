"""`set()` and `frozenset()` of a list of tuples of scalars, and `list()`
of an `OrderedDict`'s key iterator either way, give what CPython gives:
equal keys merged (`1`, `1.0` and `True` alike, NaN by identity), every
tuple kept whole, and an iterator over a changed order still raising."""

import collections
import unittest

N = 300


class SetOfTuplesTests(unittest.TestCase):
    def test_pairs(self):
        pairs = [(i, i + 1) for i in range(50)] + [(3, 4), (7, 8)]
        for _ in range(N):
            s = set(pairs)
            f = frozenset(pairs)
        self.assertEqual(len(s), 50)
        self.assertEqual(s, f)
        self.assertIn((10, 11), s)
        self.assertNotIn((11, 10), s)

    def test_numeric_equalities(self):
        items = [(1, "a"), (1.0, "a"), (True, "a"), (0, None), (False, None), (0.0, None)]
        for _ in range(N):
            s = set(items)
        self.assertEqual(len(s), 2)
        first = [t for t in s if t[1] == "a"][0]
        self.assertIs(type(first[0]), int)

    def test_nested_tuples(self):
        items = [((i, (i, str(i))), i) for i in range(20)] * 2
        for _ in range(N):
            s = set(items)
        self.assertEqual(len(s), 20)
        self.assertIn(((5, (5, "5")), 5), s)

    def test_nan_by_identity(self):
        nan = float("nan")
        items = [(nan, 1), (nan, 1), (float("nan"), 1)]
        for _ in range(N):
            s = set(items)
        self.assertEqual(len(s), 2)

    def test_unhashable_inside(self):
        with self.assertRaises(TypeError):
            set([(1, 2), (1, [2])])
        with self.assertRaises(TypeError):
            frozenset([(1, {})])

    def test_deep_and_mixed(self):
        deep = [((((1,),),),), ((((1,),),),)]
        self.assertEqual(len(set(deep)), 1)
        mixed = [(1, 2), "x", 3, (1, 2), None, (None,)]
        self.assertEqual(set(mixed), {(1, 2), "x", 3, None, (None,)})


class OrderedDictKeyDrainTests(unittest.TestCase):
    def test_reversed_and_forward(self):
        od = collections.OrderedDict.fromkeys(range(100))
        for _ in range(N):
            r = list(reversed(od))
            f = list(iter(od))
        self.assertEqual(r, list(range(99, -1, -1)))
        self.assertEqual(f, list(range(100)))

    def test_after_moves_and_removals(self):
        od = collections.OrderedDict.fromkeys(range(100))
        for k in range(90, 60, -1):
            od.move_to_end(k, last=False)
        for k in range(0, 100, 7):
            del od[k]
        model = [k for k in list(range(61, 91)) + list(range(61)) + list(range(91, 100))
                 if k % 7]
        self.assertEqual(list(od), model)
        self.assertEqual(list(reversed(od)), model[::-1])
        self.assertEqual(tuple(reversed(od)), tuple(model[::-1]))
        self.assertEqual(sorted(reversed(od)), sorted(model))

    def test_partly_stepped(self):
        od = collections.OrderedDict.fromkeys("abcdef")
        it = reversed(od)
        self.assertEqual(next(it), "f")
        self.assertEqual(next(it), "e")
        self.assertEqual(list(it), ["d", "c", "b", "a"])
        self.assertEqual(list(it), [])
        it = iter(od)
        next(it)
        self.assertEqual(list(it), list("bcdef"))

    def test_changed_order_raises(self):
        od = collections.OrderedDict.fromkeys(range(10))
        it = reversed(od)
        od.move_to_end(3)
        with self.assertRaises(RuntimeError):
            list(it)
        it = iter(od)
        od[42] = None
        with self.assertRaises(RuntimeError):
            list(it)

    def test_values_and_items_views(self):
        od = collections.OrderedDict((k, k * 2) for k in range(5))
        self.assertEqual(list(reversed(od.values())), [8, 6, 4, 2, 0])
        self.assertEqual(list(reversed(od.items()))[0], (4, 8))
        self.assertEqual(list(reversed(od.keys())), [4, 3, 2, 1, 0])


if __name__ == "__main__":
    unittest.main()
