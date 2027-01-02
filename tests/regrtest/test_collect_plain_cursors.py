"""list(it) and tuple(it) of a list's, tuple's or range's own iterator, and
list(g) of a groupby group over a string, in hot code: the items left, the
iterator exhausted afterwards, and a list that grows after its iterator
ended staying ended."""

import gc
import itertools
import unittest
import weakref


class CollectPlainCursorTest(unittest.TestCase):
    def test_partly_consumed(self):
        for _ in range(2000):
            it = iter([1, 2, 3])
            next(it)
            self.assertEqual(list(it), [2, 3])
            self.assertEqual(list(it), [])
            t = iter((4, 5, 6))
            self.assertEqual(tuple(t), (4, 5, 6))
            self.assertEqual(next(t, "end"), "end")

    def test_ranges(self):
        for n in range(2000):
            k = n % 7
            self.assertEqual(list(reversed(range(k))), list(range(k - 1, -1, -1)))
            self.assertEqual(tuple(iter(range(0, k * 3, 3))), tuple(range(0, k * 3, 3)))
            r = iter(range(-3, 3))
            next(r)
            self.assertEqual(list(r), [-2, -1, 0, 1, 2])
            self.assertEqual(list(r), [])
            big = 2**62
            self.assertEqual(list(reversed(range(big, big + 3))), [big + 2, big + 1, big])

    def test_list_grows_after_end(self):
        for _ in range(2000):
            xs = [1, 2]
            it = iter(xs)
            self.assertEqual(list(it), [1, 2])
            xs.append(3)
            self.assertEqual(list(it), [])

    def test_list_grows_before_end(self):
        for _ in range(2000):
            xs = [1, 2]
            it = iter(xs)
            next(it)
            xs.append(3)
            self.assertEqual(list(it), [2, 3])

    def test_other_iterators(self):
        for _ in range(2000):
            s = iter("abc")
            next(s)
            self.assertEqual(list(s), ["b", "c"])
            self.assertEqual(list(iter(b"ab")), [97, 98])

            class L(list):
                pass

            self.assertEqual(list(iter(L([5, 6]))), [5, 6])

    def test_items_released_with_iterator(self):
        class Obj:
            pass

        for _ in range(200):
            o = Obj()
            ref = weakref.ref(o)
            it = iter([o])
            del o
            got = list(it)
            self.assertIs(got[0], ref())
            del got
            gc.collect()
            self.assertIsNone(ref())


class GroupbyStringTest(unittest.TestCase):
    def test_groups(self):
        for _ in range(2000):
            got = [(k, len(list(g))) for k, g in itertools.groupby("aaabbc")]
            self.assertEqual(got, [("a", 3), ("b", 2), ("c", 1)])

    def test_non_ascii_and_skipped_groups(self):
        for _ in range(2000):
            got = [(k, "".join(g)) for k, g in itertools.groupby("ééxyy中")]
            self.assertEqual(
                got, [("é", "éé"), ("x", "x"), ("y", "yy"), ("中", "中")]
            )
            keys = [k for k, _ in itertools.groupby("aabbbc")]
            self.assertEqual(keys, ["a", "b", "c"])

    def test_group_after_advancing(self):
        for _ in range(2000):
            gb = itertools.groupby("xxyy")
            k1, g1 = next(gb)
            self.assertEqual(next(g1), "x")
            self.assertEqual(list(g1), ["x"])
            k2, g2 = next(gb)
            self.assertEqual((k2, list(g2)), ("y", ["y", "y"]))
            self.assertEqual(list(g1), [])
            self.assertEqual(next(gb, None), None)


if __name__ == "__main__":
    unittest.main()
