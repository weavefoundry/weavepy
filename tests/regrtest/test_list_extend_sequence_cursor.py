"""list.extend of a tuple's or list's iterator in hot loops: partly
consumed cursors, exhausted cursors, cursors over lists that change
afterward, list-subclass sources, items with __del__, and the tuple
built from the result (as inspect.Signature.bind does)."""

import gc
import unittest

N = 300


class Tracked:
    dead = 0

    def __del__(self):
        Tracked.dead += 1


class L(list):
    pass


class CursorExtendTest(unittest.TestCase):
    def test_partly_consumed(self):
        args = (1, "two", 3.0, None)
        for _ in range(N):
            it = iter(args)
            first = next(it)
            values = [first]
            values.extend(it)
            self.assertEqual(tuple(values), args)
            self.assertEqual(list(it), [])
            with self.assertRaises(StopIteration):
                next(it)

    def test_list_cursor_then_growth(self):
        for i in range(N):
            src = [i, i + 1]
            it = iter(src)
            out = []
            out.extend(it)
            self.assertEqual(out, [i, i + 1])
            src.append(99)
            # An exhausted list iterator stays exhausted.
            self.assertEqual(list(it), [])

    def test_fresh_and_empty(self):
        for _ in range(N):
            out = [0]
            out.extend(iter(()))
            out.extend(iter([]))
            out.extend(iter((1, 2)))
            out.extend(iter([3]))
            self.assertEqual(out, [0, 1, 2, 3])

    def test_subclass_source(self):
        src = L([1, 2, 3])
        for _ in range(N):
            out = []
            out.extend(iter(src))
            self.assertEqual(out, [1, 2, 3])

    def test_items_with_del(self):
        Tracked.dead = 0
        for _ in range(N // 3):
            it = iter([Tracked(), Tracked()])
            next(it)
            out = []
            out.extend(it)
            self.assertEqual(len(out), 1)
            del out, it
        gc.collect()
        self.assertEqual(Tracked.dead, 2 * (N // 3))

    def test_extend_other_list_cursor(self):
        a = [1, 2]
        b = [3, 4]
        for _ in range(N):
            x = list(a)
            x.extend(iter(b))
            self.assertEqual(x, [1, 2, 3, 4])

    def test_cursor_shared_by_two_lists(self):
        for _ in range(N):
            it = iter((1, 2, 3, 4))
            a = [next(it)]
            b = [next(it)]
            a.extend(it)
            b.extend(it)
            self.assertEqual((a, b), ([1, 3, 4], [2]))


if __name__ == "__main__":
    unittest.main()
