"""Lanes found by the i102 sweep's second pass: `sorted` and `list.sort` of
machine ints, the generic call's hot builtins, and leaf halves under plain
views (`heapq`, `bisect.insort`, `set.add`, `dict.get`, `min`, `max`, `sum`,
`any`, `all`)."""

import unittest

N = 300


class IntSortTests(unittest.TestCase):
    def test_sorted_ints(self):
        xs = [5, 3, 1, 4, 2, 3, -7, 2 ** 62]
        for _ in range(N):
            self.assertEqual(sorted(xs), [-7, 1, 2, 3, 3, 4, 5, 2 ** 62])
            self.assertEqual(sorted(xs, reverse=True),
                             [2 ** 62, 5, 4, 3, 3, 2, 1, -7])
            self.assertEqual(xs, [5, 3, 1, 4, 2, 3, -7, 2 ** 62])
            ys = list(xs)
            ys.sort()
            self.assertEqual(ys, sorted(xs))
            ys.sort(reverse=True)
            self.assertEqual(ys[0], 2 ** 62)
            self.assertEqual(sorted([]), [])
            self.assertEqual(sorted([1]), [1])

    def test_mixed_kinds_keep_stability(self):
        for _ in range(N):
            got = sorted([1, True, 0, False, 1.0, 2 ** 70])
            self.assertEqual([type(x).__name__ for x in got],
                             ["int", "bool", "int", "bool", "float", "int"])
            got = sorted([True, 1], reverse=True)
            self.assertIs(got[0], True)
            got = sorted([1.0, 1], reverse=True)
            self.assertIs(type(got[0]), float)
            self.assertEqual(sorted([3, 1, 2], key=lambda x: -x), [3, 2, 1])

    def test_large_and_sorted_input(self):
        import random
        r = random.Random(5)
        xs = [r.randrange(-1000, 1000) for _ in range(500)]
        for _ in range(N // 30):
            self.assertEqual(sorted(xs), sorted(xs, key=lambda v: v))
            self.assertEqual(sorted(range(100, 0, -1)), list(range(1, 101)))
            self.assertEqual(sorted(xs, reverse=True), sorted(xs)[::-1])

    def test_sort_errors_and_kwargs(self):
        with self.assertRaises(TypeError):
            sorted([1, "a"])
        with self.assertRaises(TypeError):
            sorted()
        with self.assertRaises(TypeError):
            [3, 1].sort(1)
        self.assertEqual(sorted(iter([3, 1, 2])), [1, 2, 3])


class PlainViewLeafTests(unittest.TestCase):
    def test_heap(self):
        import heapq
        for _ in range(N):
            h = []
            for x in (5, 1, 4, 1, 3, 9, 2):
                heapq.heappush(h, x)
            self.assertEqual([heapq.heappop(h) for _ in range(7)],
                             [1, 1, 2, 3, 4, 5, 9])
            with self.assertRaises(IndexError):
                heapq.heappop(h)
            h = [(2, "b"), (1, "a")]
            heapq.heapify(h)
            heapq.heappush(h, (0, "z"))
            self.assertEqual(heapq.heappop(h), (0, "z"))

    def test_insort_and_set_add(self):
        import bisect
        for _ in range(N):
            xs = []
            for j in (5, 1, 4, 2, 3):
                bisect.insort(xs, j)
            self.assertEqual(xs, [1, 2, 3, 4, 5])
            bisect.insort_left(xs, 3)
            self.assertEqual(xs.count(3), 2)
            s = set()
            for v in (1, "a", 2.5, 1, (1, 2), "a"):
                s.add(v)
            self.assertEqual(len(s), 4)
            with self.assertRaises(TypeError):
                s.add([])

    def test_dict_get(self):
        d = {"a": 1, 2: "two"}
        for _ in range(N):
            self.assertEqual(d.get("a"), 1)
            self.assertEqual(d.get(2), "two")
            self.assertIsNone(d.get("b"))
            self.assertEqual(d.get("b", 0), 0)
            self.assertEqual(d.get(2.0), "two")
            with self.assertRaises(TypeError):
                d.get([])

    def test_min_max_sum_any(self):
        class I(int):
            pass

        xs = [5, 3, 9, 1]
        for _ in range(N):
            self.assertEqual((min(xs), max(xs)), (1, 9))
            self.assertEqual((min((2.5, 1, 3)), max([1, 2.5])), (1, 2.5))
            self.assertEqual(max(["b", "a", "c"]), "c")
            self.assertEqual(max([1, 2 ** 70, I(5)]), 2 ** 70)
            self.assertIs(type(min([I(1), 3])), I)
            a, b = (1, 1)
            self.assertIs(max([a, 1.0]), a)
            self.assertEqual(sum(xs), 18)
            self.assertEqual(sum([1, 2.5]), 3.5)
            self.assertEqual(sum(bytearray(b"\x01\x02")), 3)
            self.assertEqual(max(bytearray(b"\x01\x09")), 9)
            self.assertTrue(any([0, "", 3]))
            self.assertFalse(all([1, None]))
            self.assertTrue(all([]))
        with self.assertRaises(ValueError):
            max([])
        with self.assertRaises(TypeError):
            min([1, "a"])


if __name__ == "__main__":
    unittest.main()
