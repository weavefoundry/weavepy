"""list(map(T, xs)) and tuple(map(T, xs)) of a builtin type over a list's
or tuple's cursor, in hot code: every item converted, or, when one item's
conversion runs code or raises, the general drain from the first item, with
nothing taken twice or lost."""

import gc
import unittest
import weakref


class Num:
    def __init__(self, v):
        self.v = v
        self.calls = 0

    def __int__(self):
        self.calls += 1
        return self.v


class IntSub(int):
    pass


class StrSub(str):
    pass


def ints(parts):
    return list(map(int, parts))


def int_tuple(parts):
    return tuple(map(int, parts))


def floats(parts):
    return list(map(float, parts))


def strs(parts):
    return list(map(str, parts))


class MapTypeDrainTest(unittest.TestCase):
    def test_split_ints(self):
        for i in range(3000):
            s = "%d,%d,-3, 4 " % (i, i + 1)
            self.assertEqual(ints(s.split(",")), [i, i + 1, -3, 4])
            self.assertEqual(int_tuple(s.split(",")), (i, i + 1, -3, 4))

    def test_tuple_source_and_empty(self):
        for _ in range(3000):
            self.assertEqual(ints(("1", "22", "333")), [1, 22, 333])
            self.assertEqual(ints([]), [])
            self.assertEqual(int_tuple(()), ())

    def test_floats_and_strs(self):
        for i in range(3000):
            self.assertEqual(floats(["1.5", "2", "-0.25"]), [1.5, 2.0, -0.25])
            self.assertEqual(strs([i, "a", 2.5]), [str(i), "a", "2.5"])

    def test_bad_item_raises_after_earlier_items(self):
        for _ in range(3000):
            parts = ["1", "2", "x", "4"]
            with self.assertRaises(ValueError):
                ints(parts)
            it = iter(["1", "x", "3"])
            m = map(int, it)
            with self.assertRaises(ValueError):
                list(m)
            # The map went past the bad item, as CPython's does.
            self.assertEqual(list(m), [3])

    def test_item_with_dunder_runs_once(self):
        for i in range(3000):
            n = Num(i)
            self.assertEqual(ints(["1", n, "3"]), [1, i, 3])
            self.assertEqual(n.calls, 1)

    def test_subclass_items(self):
        for i in range(3000):
            r = ints([IntSub(i), StrSub("7")])
            self.assertEqual(r, [i, 7])
            self.assertIs(type(r[0]), int)
            self.assertIs(type(r[1]), int)

    def test_partly_consumed_iterator(self):
        for _ in range(3000):
            it = iter(["1", "2", "3", "4"])
            next(it)
            m = map(int, it)
            self.assertEqual(next(m), 2)
            self.assertEqual(list(m), [3, 4])
            self.assertEqual(list(m), [])
            self.assertEqual(list(it), [])

    def test_shared_iterator_is_exhausted(self):
        for _ in range(3000):
            xs = ["5", "6"]
            it = iter(xs)
            self.assertEqual(list(map(int, it)), [5, 6])
            self.assertEqual(next(it, "end"), "end")
            self.assertEqual(xs, ["5", "6"])

    def test_source_released_at_end(self):
        class L(list):
            pass

        for _ in range(300):
            src = L(["1", "2"])
            ref = weakref.ref(src)
            it = iter(src)
            del src
            self.assertEqual(list(map(int, it)), [1, 2])
            gc.collect()
            self.assertIsNone(ref())


if __name__ == "__main__":
    unittest.main()
