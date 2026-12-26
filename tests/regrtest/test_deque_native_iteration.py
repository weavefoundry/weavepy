"""A deque's `for` loops, `list()`/`sorted()`/`sum()`, `in`, `copy()`
and construction from a range, a str or with a positional `maxlen`:
the native lanes match the Python methods, for subclasses that override
them, for items whose `__eq__` runs code, and when the deque changes
under a loop."""

import collections
import unittest
from collections import deque

N = 300


class Loud(deque):
    def __iter__(self):
        return iter(["loud"])


class Counted(deque):
    def __len__(self):
        Counted.calls += 1
        return super().__len__()


Counted.calls = 0


class Picky(deque):
    def __contains__(self, x):
        return x == "picky"


class Quiet(deque):
    pass


class Eq:
    def __init__(self, v):
        self.v = v
        self.asked = 0

    def __eq__(self, other):
        self.asked += 1
        return self.v == other


def loop(it):
    out = []
    for x in it:
        out.append(x)
    return out


class ForLoopTests(unittest.TestCase):
    def test_plain_loops(self):
        d = deque(range(12))
        for _ in range(N):
            self.assertEqual(loop(d), list(range(12)))
            t = 0
            for x in d:
                t += x
            self.assertEqual(t, 66)
        self.assertEqual(loop(deque()), [])

    def test_after_popleft_and_rotate(self):
        for _ in range(N):
            d = deque(range(10))
            d.popleft()
            d.popleft()
            d.appendleft("L")
            d.rotate(2)
            self.assertEqual(loop(d), [8, 9, "L", 2, 3, 4, 5, 6, 7])
            self.assertEqual(list(d), loop(d))

    def test_mutation_under_a_loop_raises(self):
        for _ in range(50):
            d = deque(range(5))
            seen = []
            with self.assertRaises(RuntimeError):
                for x in d:
                    seen.append(x)
                    if x == 2:
                        d.append(99)
            self.assertEqual(seen, [0, 1, 2])
            d = deque(range(5))
            with self.assertRaises(RuntimeError):
                for x in d:
                    d.popleft()

    def test_item_assignment_under_a_loop_is_seen(self):
        for _ in range(50):
            d = deque([1, 2, 3])
            seen = []
            for x in d:
                seen.append(x)
                d[2] = "new"
            self.assertEqual(seen, [1, 2, "new"])

    def test_break_and_the_iterator_object(self):
        d = deque(range(6))
        for _ in range(N):
            for x in d:
                if x == 3:
                    break
            self.assertEqual(x, 3)
        it = iter(d)
        self.assertEqual(type(it).__name__, "_deque_iterator")
        self.assertEqual(next(it), 0)
        self.assertEqual(it.__length_hint__(), 5)
        self.assertEqual(list(it), [1, 2, 3, 4, 5])
        self.assertEqual(list(it), [])

    def test_subclasses(self):
        for _ in range(N):
            self.assertEqual(loop(Loud([1, 2])), ["loud"])
            self.assertEqual(list(Loud([1, 2])), ["loud"])
            self.assertEqual(loop(Quiet([1, 2])), [1, 2])
            self.assertEqual(list(Quiet("ab")), ["a", "b"])
        before = Counted.calls
        self.assertEqual(list(Counted([1, 2, 3])), [1, 2, 3])
        self.assertEqual(sorted(Counted([3, 1, 2])), [1, 2, 3])
        self.assertGreaterEqual(Counted.calls, before)

    def test_nested_and_shared(self):
        d = deque(range(4))
        for _ in range(N):
            pairs = []
            for a in d:
                for b in d:
                    if a < b:
                        pairs.append((a, b))
            self.assertEqual(len(pairs), 6)
            self.assertEqual([x for x in d if x % 2], [1, 3])
            self.assertEqual(sum(x for x in d), 6)


class CollectTests(unittest.TestCase):
    def test_collectors(self):
        d = deque([3, 1, 2])
        d.appendleft(9)
        d.popleft()
        for _ in range(N):
            self.assertEqual(list(d), [3, 1, 2])
            self.assertEqual(tuple(d), (3, 1, 2))
            self.assertEqual(sorted(d), [1, 2, 3])
            self.assertEqual(set(d), {1, 2, 3})
            self.assertEqual(sum(d), 6)
            self.assertEqual(max(d), 3)
            self.assertEqual("-".join(map(str, d)), "3-1-2")
            self.assertEqual(dict(deque([("a", 1), ("b", 2)])), {"a": 1, "b": 2})
            a, b, c = d
            self.assertEqual((a, b, c), (3, 1, 2))
            self.assertEqual([*d, *d], [3, 1, 2, 3, 1, 2])

    def test_copy_is_a_snapshot(self):
        d = deque([[1], [2]])
        got = list(d)
        d.append([3])
        self.assertEqual(got, [[1], [2]])
        self.assertIs(got[0], d[0])


class ContainsTests(unittest.TestCase):
    def test_plain_items(self):
        d = deque(["a", 1, 2.5, None, b"x", True])
        d.appendleft("gone")
        d.popleft()
        for _ in range(N):
            self.assertIn("a", d)
            self.assertIn(1, d)
            self.assertIn(1.0, d)
            self.assertIn(None, d)
            self.assertNotIn("gone", d)
            self.assertNotIn(7, d)
            self.assertNotIn("b", deque())
            self.assertTrue(d.__contains__(2.5))
            self.assertTrue(deque.__contains__(d, b"x"))

    def test_items_with_eq(self):
        for _ in range(50):
            e = Eq(5)
            d = deque([1, e, 3])
            self.assertIn(5, d)
            self.assertGreater(e.asked, 0)
            self.assertNotIn(6, d)
            self.assertIn(e, d)
            nan = float("nan")
            self.assertIn(nan, deque([nan]))
            self.assertNotIn(float("nan"), deque([nan]))

    def test_eq_that_mutates_raises(self):
        d = deque(range(3))

        class Evil:
            def __eq__(self, other):
                d.clear()
                return False

        with self.assertRaises(RuntimeError):
            Evil() in d

    def test_subclass_override(self):
        for _ in range(N):
            self.assertIn("picky", Picky())
            self.assertNotIn(1, Picky([1]))
            self.assertIn(1, Quiet([1]))


class ConstructionTests(unittest.TestCase):
    def test_sources(self):
        for _ in range(N):
            self.assertEqual(list(deque(range(5))), [0, 1, 2, 3, 4])
            self.assertEqual(list(deque(range(10, 0, -3))), [10, 7, 4, 1])
            self.assertEqual(list(deque(range(0))), [])
            self.assertEqual(list(deque("héllo")), ["h", "é", "l", "l", "o"])
            self.assertEqual(list(deque(x * 2 for x in range(3))), [0, 2, 4])
            self.assertEqual(list(deque({"a": 1, "b": 2})), ["a", "b"])
            self.assertEqual(list(deque(deque([1, 2]))), [1, 2])

    def test_positional_maxlen(self):
        for _ in range(N):
            d = deque([1, 2, 3, 4], 2)
            self.assertEqual((list(d), d.maxlen), ([3, 4], 2))
            d.append(5)
            self.assertEqual(list(d), [4, 5])
            self.assertEqual(list(deque((1, 2, 3), 0)), [])
            self.assertEqual(deque([1, 2], None).maxlen, None)
            self.assertEqual(list(deque([1, 2], 9)), [1, 2])
            self.assertEqual(list(deque(range(6), 3)), [3, 4, 5])
            self.assertEqual(list(deque("abcd", 2)), ["c", "d"])
        with self.assertRaises(ValueError):
            deque([1], -1)
        with self.assertRaises(TypeError):
            deque([1], "2")
        with self.assertRaises(TypeError):
            deque(5)

    def test_copy_keeps_maxlen_and_class(self):
        for _ in range(N):
            d = deque([1, 2, 3], maxlen=3)
            c = d.copy()
            self.assertEqual((list(c), c.maxlen), ([1, 2, 3], 3))
            c.append(4)
            self.assertEqual((list(c), list(d)), ([2, 3, 4], [1, 2, 3]))
            q = Quiet([1, 2]).copy()
            self.assertIs(type(q), Quiet)
            self.assertEqual(list(q), [1, 2])

    def test_extend_from_other_iterables(self):
        for _ in range(N):
            d = deque([0])
            d.extend(range(1, 4))
            d.extend(x for x in "ab")
            d.extendleft(iter([-1, -2]))
            self.assertEqual(list(d), [-2, -1, 0, 1, 2, 3, "a", "b"])
            m = deque(maxlen=3)
            m.extend(range(10))
            self.assertEqual(list(m), [7, 8, 9])
            m.extendleft(range(2))
            self.assertEqual(list(m), [1, 0, 7])

    def test_extend_error_midway_keeps_earlier_items(self):
        def gen():
            yield 1
            yield 2
            raise KeyError("stop here")

        d = deque()
        with self.assertRaises(KeyError):
            d.extend(gen())
        self.assertEqual(list(d), [1, 2])
        with self.assertRaises(TypeError):
            d.extend(5)
        self.assertEqual(list(d), [1, 2])

    def test_extend_with_own_iterator_raises(self):
        d = deque([1, 2, 3])
        with self.assertRaises(RuntimeError):
            d.extend(iter(d))
        d = deque([1, 2])
        d.extend(d)
        self.assertEqual(list(d), [1, 2, 1, 2])


if __name__ == "__main__":
    unittest.main()
