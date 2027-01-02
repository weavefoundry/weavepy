"""`for` loops over `itertools.repeat` in hot functions.

Compiled loops step a `repeat` in place: each item, the count's end, and
the iterator's release at the end when nothing else holds it. These
loops run often enough to compile and check the items, the counts left
in an iterator shared between loops, and the release of the repeated
object.
"""

import gc
import itertools
import unittest
from itertools import repeat

ROUNDS = 3000


def collect(it):
    out = []
    for x in it:
        out.append(x)
    return out


def first(it, n):
    out = []
    for x in it:
        out.append(x)
        if len(out) == n:
            break
    return out


def comprehension(x, n):
    return [y for y in repeat(x, n)]


def count_none(n):
    k = 0
    for _ in repeat(None, n):
        k += 1
    return k


class Tracked:
    alive = 0

    def __init__(self):
        Tracked.alive += 1

    def __del__(self):
        Tracked.alive -= 1


class RepeatLoopTests(unittest.TestCase):
    def test_items_and_ends(self):
        big = 2**70
        for _ in range(ROUNDS):
            self.assertEqual(comprehension(None, 3), [None, None, None])
            self.assertEqual(comprehension(7, 2), [7, 7])
            self.assertEqual(comprehension(-1, 1), [-1])
            self.assertEqual(comprehension("s", 2), ["s", "s"])
            self.assertEqual(comprehension(2.5, 2), [2.5, 2.5])
            self.assertEqual(comprehension(big, 2), [big, big])
            self.assertEqual(comprehension(True, 1), [True])
            self.assertEqual(comprehension(None, 0), [])
            self.assertEqual(comprehension(None, -4), [])
            self.assertEqual(count_none(5), 5)

    def test_same_object_each_time(self):
        box = [1]
        for _ in range(ROUNDS):
            items = comprehension(box, 3)
            self.assertTrue(all(x is box for x in items))
        self.assertEqual(box, [1])

    def test_shared_iterator(self):
        for _ in range(ROUNDS):
            it = repeat("a", 5)
            self.assertEqual(first(it, 2), ["a", "a"])
            self.assertEqual(collect(it), ["a", "a", "a"])
            self.assertEqual(collect(it), [])
            self.assertEqual(repr(it), "repeat('a', 0)")

    def test_unbounded(self):
        for _ in range(ROUNDS):
            it = repeat(3)
            self.assertEqual(first(it, 4), [3, 3, 3, 3])
            self.assertEqual(repr(it), "repeat(3)")

    def test_length_hint(self):
        for _ in range(ROUNDS):
            it = repeat(0, 4)
            first(it, 1)
            self.assertEqual(it.__length_hint__(), 3)

    def test_release_of_repeated_object(self):
        gc.collect()
        before = Tracked.alive
        for _ in range(ROUNDS):
            self.assertEqual(len(collect(repeat(Tracked(), 2))), 2)
            self.assertEqual(Tracked.alive, before)
        it = repeat(Tracked(), 1)
        collect(it)
        self.assertEqual(Tracked.alive, before + 1)
        del it
        gc.collect()
        self.assertEqual(Tracked.alive, before)

    def test_repeat_feeding_other_adapters(self):
        for _ in range(ROUNDS):
            self.assertEqual(collect(zip(repeat(1, 3), "abcd")), [(1, "a"), (1, "b"), (1, "c")])
            self.assertEqual(collect(itertools.islice(repeat("x"), 2)), ["x", "x"])
            self.assertEqual(collect(map(str, repeat(4, 2))), ["4", "4"])


if __name__ == "__main__":
    unittest.main()
