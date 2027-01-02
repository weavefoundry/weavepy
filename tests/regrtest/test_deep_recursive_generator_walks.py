"""Recursive generators nested deeper than a handful of levels.

A walk of a tree by recursive generators nests one generator a level;
compiled code steps the inner generators of a walk from inside the outer
ones' own steps, and a relay loop (``for x in inner: yield x``) can pass
an item up without running its own frame.  These walks must give what
CPython gives at any depth, with the loop variables, exceptions, closing
and the recursion limit all behaving as they do there.
"""

import gc
import sys
import unittest


class Node:
    __slots__ = ("v", "l", "r")

    def __init__(self, v, l=None, r=None):
        self.v = v
        self.l = l
        self.r = r


def build(lo, hi):
    if lo >= hi:
        return None
    m = (lo + hi) // 2
    return Node(m, build(lo, m), build(m + 1, hi))


def relay(n):
    if n is None:
        return
    for x in relay(n.l):
        yield x
    yield n.v
    for x in relay(n.r):
        yield x


def scaled(n):
    if n is None:
        return
    for x in scaled(n.l):
        yield x * 2
    yield n.v
    for x in scaled(n.r):
        yield x + 1


def delegating(n):
    if n is None:
        return
    yield from delegating(n.l)
    yield n.v
    yield from delegating(n.r)


def expected_scaled(n):
    if n is None:
        return []
    return ([x * 2 for x in expected_scaled(n.l)] + [n.v]
            + [x + 1 for x in expected_scaled(n.r)])


def chain(depth):
    """A spine of relays `depth` deep over three items."""
    if depth == 0:
        yield 1
        yield 2
        yield 3
        return
    for x in chain(depth - 1):
        yield x


class Boom(Exception):
    pass


def failing(depth, at):
    if depth == 0:
        for i in range(5):
            if i == at:
                raise Boom(i)
            yield i
        return
    for x in failing(depth - 1, at):
        yield x


class Tracked:
    dead = 0

    def __init__(self, v):
        self.v = v

    def __del__(self):
        Tracked.dead += 1


def tracked(depth, n):
    if depth == 0:
        for i in range(n):
            yield Tracked(i)
        return
    for x in tracked(depth - 1, n):
        yield x


ROUNDS = 30


class DeepWalkTests(unittest.TestCase):

    def check_walks(self, size):
        t = build(0, size)
        want = list(range(size))
        want_scaled = expected_scaled(t)
        for _ in range(ROUNDS):
            self.assertEqual(list(relay(t)), want)
            self.assertEqual(sum(relay(t)), sum(want))
            self.assertEqual(list(scaled(t)), want_scaled)
            self.assertEqual(sum(scaled(t)), sum(want_scaled))
            self.assertEqual(list(delegating(t)), want)
            got = []
            for v in scaled(t):
                got.append(v)
            self.assertEqual(got, want_scaled)

    def test_shallow_tree(self):
        self.check_walks(127)

    def test_ten_levels(self):
        self.check_walks(1023)

    def test_twelve_levels(self):
        self.check_walks(4095)

    def test_spines(self):
        for depth in (1, 7, 8, 9, 10, 16, 17, 40, 100, 150):
            for _ in range(5):
                self.assertEqual(list(chain(depth)), [1, 2, 3], depth)
                self.assertEqual(sum(chain(depth)), 6, depth)

    def test_raise_from_the_bottom(self):
        for depth in (3, 12, 30):
            for at in (0, 2, 4):
                for _ in range(10):
                    got = []
                    with self.assertRaises(Boom) as cm:
                        for x in failing(depth, at):
                            got.append(x)
                    self.assertEqual(got, list(range(at)))
                    self.assertEqual(cm.exception.args, (at,))

    def test_partial_walk_then_close(self):
        t = build(0, 1023)
        for _ in range(ROUNDS):
            g = scaled(t)
            first = [next(g) for _ in range(5)]
            self.assertEqual(first, expected_scaled(t)[:5])
            g.close()
            self.assertIsNone(g.gi_frame)
            with self.assertRaises(StopIteration):
                next(g)

    def test_throw_into_a_deep_walk(self):
        for _ in range(ROUNDS):
            g = chain(20)
            self.assertEqual(next(g), 1)
            with self.assertRaises(Boom):
                g.throw(Boom("x"))
            with self.assertRaises(StopIteration):
                next(g)

    def test_loop_variable_seen_through_the_frame(self):
        for _ in range(ROUNDS):
            g = chain(12)
            outs = []
            for _ in range(3):
                outs.append(next(g))
                self.assertEqual(g.gi_frame.f_locals["x"], outs[-1])
            self.assertEqual(outs, [1, 2, 3])
            with self.assertRaises(StopIteration):
                next(g)

    def test_items_released(self):
        Tracked.dead = 0
        total = 0
        for _ in range(ROUNDS):
            for x in tracked(15, 6):
                total += x.v
            x = None
        gc.collect()
        self.assertEqual(total, ROUNDS * 15)
        self.assertEqual(Tracked.dead, ROUNDS * 6)

    def test_recursion_limit(self):
        old = sys.getrecursionlimit()
        try:
            sys.setrecursionlimit(200)
            with self.assertRaises(RecursionError):
                for _ in chain(400):
                    pass
            self.assertEqual(list(chain(50)), [1, 2, 3])
        finally:
            sys.setrecursionlimit(old)

    def test_generator_running_inside_its_own_walk(self):
        def walk(depth, box):
            if depth == 0:
                yield box[0].gi_running
                return
            for x in walk(depth - 1, box):
                yield x
        for depth in (2, 12, 30):
            for _ in range(10):
                box = [None]
                g = walk(depth, box)
                box[0] = g
                self.assertEqual(list(g), [True])


if __name__ == "__main__":
    unittest.main()
