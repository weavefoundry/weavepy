"""deque.extend() and extendleft() of lists and tuples, tuple and list
displays of four or more items, and list += list.

Loops run each operation enough times for compiled code to take it.
"""

import collections
import gc
import unittest

LOOPS = 3000


class Tracked:
    """Counts its live instances."""

    live = 0

    def __init__(self, v):
        self.v = v
        Tracked.live += 1

    def __del__(self):
        Tracked.live -= 1


class DequeExtend(unittest.TestCase):
    def test_extendleft_order(self):
        d = collections.deque()
        for n in range(LOOPS // 10):
            d.extendleft((n, n + 1, n + 2))
        self.assertEqual(len(d), 3 * (LOOPS // 10))
        last = LOOPS // 10 - 1
        self.assertEqual(list(d)[:3], [last + 2, last + 1, last])
        self.assertEqual(d[-1], 0)

    def test_extend_both_sides(self):
        d = collections.deque([0])
        for n in range(1, 200):
            d.extend([n, -n])
            d.extendleft([n * 10])
        ref = [0]
        for n in range(1, 200):
            ref.extend([n, -n])
            ref[:0] = [n * 10]
        self.assertEqual(list(d), ref)
        d.popleft()
        d.extendleft(())
        d.extend([])
        self.assertEqual(list(d), ref[1:])

    def test_maxlen(self):
        for n in range(LOOPS // 10):
            d = collections.deque([1, 2, 3], maxlen=4)
            d.extendleft((4, 5, 6))
            self.assertEqual(list(d), [6, 5, 4, 1])
            d.extend([7, 8, 9, 10, 11])
            self.assertEqual(list(d), [8, 9, 10, 11])
            d.extendleft(range(3))
            self.assertEqual(list(d), [2, 1, 0, 8])

    def test_trimmed_items_released(self):
        d = collections.deque(maxlen=3)
        for n in range(300):
            d.extend([Tracked(n), Tracked(n)])
            d.extendleft((Tracked(n),))
        self.assertEqual([x.v for x in d][:1], [299])
        del d
        gc.collect()
        self.assertEqual(Tracked.live, 0)

    def test_extend_from_own_list_alias(self):
        d = collections.deque([1, 2, 3])
        for n in range(200):
            d.extend(list(d)[:1])
            d.extendleft(tuple(d)[-1:])
        self.assertEqual(len(d), 403)

    def test_extend_self(self):
        d = collections.deque([1, 2])
        d.extend(d)
        self.assertEqual(list(d), [1, 2, 1, 2])
        d.extendleft(d)
        self.assertEqual(list(d), [2, 1, 2, 1, 1, 2, 1, 2])

    def test_mutation_during_iteration_detected(self):
        d = collections.deque([1, 2, 3])
        with self.assertRaises(RuntimeError):
            for x in d:
                d.extend((4, 5))
        with self.assertRaises(RuntimeError):
            for x in d:
                d.extendleft([0])


class Displays(unittest.TestCase):
    def test_tuple_displays(self):
        total = 0
        for n in range(LOOPS):
            t = (n, n + 1, "x", n * 2, None)
            total += t[0] + t[3]
            self.assertEqual(len(t), 5)
            u = (n, n, n, n, n, n, n, n, n, n, n, n, n, n, n, n, n)
            self.assertEqual(u.count(n), 17)
        self.assertEqual(total, sum(3 * n for n in range(LOOPS)))

    def test_displays_of_objects(self):
        for n in range(300):
            objs = (Tracked(n), Tracked(n), Tracked(n), Tracked(n))
            lst = [objs[0], objs[1], objs[2], objs[3], objs]
            self.assertIs(lst[4], objs)
            del objs, lst
        gc.collect()
        self.assertEqual(Tracked.live, 0)

    def test_list_extend_with_display(self):
        xs = []
        for n in range(LOOPS // 10):
            xs.extend((n, n, n, n, n, n, n, n))
        self.assertEqual(len(xs), 8 * (LOOPS // 10))
        self.assertEqual(xs[-1], LOOPS // 10 - 1)


class ListIadd(unittest.TestCase):
    def test_iadd_display(self):
        x = []
        for n in range(LOOPS // 10):
            x += [n, n, "s", n]
        self.assertEqual(len(x), 4 * (LOOPS // 10))
        self.assertEqual(x[-2], "s")

    def test_iadd_self(self):
        for n in range(200):
            x = [1, 2]
            x += x
            self.assertEqual(x, [1, 2, 1, 2])

    def test_iadd_shared_operand(self):
        src = [Tracked(1), Tracked(2)]
        for n in range(200):
            x = []
            x += src
            self.assertIs(x[0], src[0])
            self.assertEqual(len(src), 2)
        del src, x
        gc.collect()
        self.assertEqual(Tracked.live, 0)


if __name__ == "__main__":
    unittest.main()
