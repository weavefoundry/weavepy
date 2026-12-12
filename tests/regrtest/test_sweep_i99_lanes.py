"""Lanes found by the i99 sweep: generators whose body is `for x in it:
yield x`, stepped on their frame without a resume."""

import gc
import sys
import unittest

N = 300


class Bag:
    def __init__(self, items):
        self.items = items

    def __iter__(self):
        for x in self.items:
            yield x


def walk(it):
    for x in it:
        yield x


def walk_split(it):
    for x in it:
        y = x
        yield y


class ForWalkTests(unittest.TestCase):
    def test_kinds(self):
        sources = [[1, 2, 3], (4, 5), range(6, 9), {"a": 1, "b": 2}, [], (),
                   range(0)]
        expect = [[1, 2, 3], [4, 5], [6, 7, 8], ["a", "b"], [], [], []]
        for _ in range(N):
            got = []
            for src in sources:
                got.append([x for x in Bag(src)])
            self.assertEqual(got, expect)

    def test_consumers(self):
        b = Bag([1, 2, 3, 4])
        for _ in range(N):
            total = 0
            for x in b:
                total += x
            self.assertEqual(total, 10)
            self.assertEqual(sum(b), 10)
            self.assertEqual(list(b), [1, 2, 3, 4])
            self.assertEqual(max(walk_split([3, 9, 2])), 9)

    def test_heap_items(self):
        items = [object() for _ in range(5)] + ["s" * 40, [1], (2, 3)]
        for _ in range(N):
            out = [x for x in walk(items)]
            self.assertEqual(len(out), len(items))
            for a, b in zip(out, items):
                self.assertIs(a, b)

    def test_consumer_appends(self):
        for _ in range(N):
            lst = [1, 2]
            seen = []
            for x in walk(lst):
                seen.append(x)
                if x < 5:
                    lst.append(x + 2)
            self.assertEqual(seen, [1, 2, 3, 4, 5, 6])

    def test_shared_iterator_end(self):
        for _ in range(N):
            lst = [1, 2, 3]
            it = iter(lst)
            self.assertEqual(list(walk(it)), [1, 2, 3])
            lst.append(4)
            self.assertEqual(list(it), [])

    def test_shared_iterator_partial(self):
        for _ in range(N):
            it = iter([1, 2, 3, 4])
            g = walk(it)
            self.assertEqual(next(g), 1)
            self.assertEqual(next(g), 2)
            self.assertEqual(next(it), 3)
            self.assertEqual(list(g), [4])

    def test_dict_changes(self):
        for i in range(N):
            d = {"a": 1, "b": 2, "c": 3}
            g = walk(d)
            self.assertEqual(next(g), "a")
            self.assertEqual(next(g), "b")
            d["z"] = 9
            with self.assertRaises(RuntimeError):
                next(g)

    def test_return_value(self):
        for _ in range(N):
            g = walk((1,))
            self.assertEqual(next(g), 1)
            with self.assertRaises(StopIteration) as cm:
                next(g)
            self.assertIsNone(cm.exception.value)
            self.assertEqual(list(g), [])

    def test_locals_and_frame(self):
        for _ in range(N):
            g = walk([10, 20, 30])
            self.assertEqual(next(g), 10)
            self.assertEqual(next(g), 20)
            self.assertEqual(g.gi_frame.f_locals["x"], 20)
            self.assertEqual(next(g), 30)
            self.assertEqual(g.gi_frame.f_locals["x"], 30)

    def test_throw_and_close(self):
        for _ in range(N):
            g = walk([1, 2, 3])
            self.assertEqual(next(g), 1)
            self.assertEqual(next(g), 2)
            with self.assertRaises(KeyError):
                g.throw(KeyError("k"))
            self.assertEqual(list(g), [])
            g = walk([1, 2, 3])
            next(g)
            next(g)
            g.close()
            self.assertIsNone(g.gi_frame)

    def test_send(self):
        for _ in range(N):
            g = walk([1, 2, 3])
            self.assertEqual(next(g), 1)
            self.assertEqual(g.send("ignored"), 2)
            self.assertEqual(next(g), 3)

    def test_list_subclass_freed_at_end(self):
        freed = []

        class L(list):
            def __del__(self):
                freed.append(1)

        for i in range(N):
            seen = []
            for x in walk(L([1, 2, 3])):
                seen.append(x)
            self.assertEqual(seen, [1, 2, 3])
            gc.collect()
            self.assertEqual(len(freed), i + 1)

    def test_previous_item_released(self):
        import weakref

        class Item:
            pass

        for _ in range(50):
            items = [Item() for _ in range(3)]
            refs = [weakref.ref(x) for x in items]
            g = walk(iter(items))
            del items
            self.assertIsNotNone(next(g))
            self.assertIsNotNone(next(g))
            gc.collect()
            # The list iterator still holds every item.
            self.assertTrue(all(r() is not None for r in refs))
            self.assertIsNotNone(next(g))
            with self.assertRaises(StopIteration):
                next(g)
            del g
            gc.collect()
            self.assertTrue(all(r() is None for r in refs))

    def test_trace_sees_lines(self):
        lines = []

        def tracer(frame, event, arg):
            if frame.f_code is walk.__code__ and event == "line":
                lines.append(frame.f_lineno)
            return tracer

        for x in walk([1, 2, 3, 4]):
            pass
        g = walk([1, 2, 3, 4])
        self.assertEqual(next(g), 1)
        sys.settrace(tracer)
        try:
            rest = list(g)
        finally:
            sys.settrace(None)
        self.assertEqual(rest, [2, 3, 4])
        self.assertGreaterEqual(len(lines), 3)

    def test_rebinding_items(self):
        b = Bag([1, 2])
        for i in range(N):
            if i == N // 2:
                b.items = (7, 8, 9)
            got = list(b)
            self.assertEqual(got, [1, 2] if i < N // 2 else [7, 8, 9])


class FsumTests(unittest.TestCase):
    def test_values(self):
        import math
        cases = [
            ([], 0.0),
            ([0.1] * 10, 1.0),
            ((1e100, 1.0, -1e100, 1e-100, 1e50, -1.0, -1e50), 1e-100),
            ([1, 2, True, 0.5], 4.5),
            ([1e-16, 1, 1e16], 1.0000000000000002e16),
            ([2.0 ** 53, -0.5, -2.0 ** -54], 2.0 ** 53 - 1.0),
            ([float(i) for i in range(1, 101)], 5050.0),
            (tuple(1.0 / (i + 1) for i in range(40)), sum(
                __import__("fractions").Fraction(1, i + 1) for i in range(40))),
        ]
        for _ in range(N):
            for xs, want in cases:
                self.assertEqual(math.fsum(xs), float(want))

    def test_many_partials(self):
        import math
        xs = [2.0 ** (k * 60) * (-1) ** k for k in range(-17, 17)]
        xs += [1.0, 2.0 ** -1000, 3.0 ** 300]
        for _ in range(N):
            self.assertEqual(math.fsum(xs), math.fsum(iter(xs)))
            self.assertEqual(math.fsum(xs), math.fsum(tuple(xs)))

    def test_specials_and_errors(self):
        import math
        inf, nan = float("inf"), float("nan")
        for _ in range(N):
            self.assertEqual(math.fsum([1.0, inf, 2.0]), inf)
            self.assertEqual(math.fsum((-inf, 1.0)), -inf)
            self.assertTrue(math.isnan(math.fsum([nan, 1.0])))
            with self.assertRaises(ValueError):
                math.fsum([inf, -inf])
            with self.assertRaises(OverflowError):
                math.fsum([1.7e308, 1.7e308])
            with self.assertRaises(TypeError):
                math.fsum([1.0, "x"])
            self.assertEqual(math.fsum([10 ** 20, 1.5]), 1e20 + 1.5)


if __name__ == "__main__":
    unittest.main()
