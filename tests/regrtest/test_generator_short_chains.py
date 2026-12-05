"""Two- and three-level `yield from` chains of short-lived generators.

A generator resting in a `yield from` whose delegate is itself in one
resumes through the chain collapse rather than level by level. A tree
walk's levels start, yield a few values and finish while their parents
rest in `yield from`: values must come out in order, each level's return
value must land in its parent's `yield from`, and `send`, `throw` and
`close` must reach the innermost level, run long enough for the walk's
code to compile.
"""

import unittest

ROUNDS = 3000


class Node:
    def __init__(self, v, kids=()):
        self.v = v
        self.kids = kids

    def walk(self):
        yield self.v
        for k in self.kids:
            yield from k.walk()

    def walk_counted(self):
        yield self.v
        n = 1
        for k in self.kids:
            n += yield from k.walk_counted()
        return n


def tree(depth, fan=3, start=0):
    if depth == 0:
        return Node(start)
    return Node(start, [tree(depth - 1, fan, start * fan + i + 1) for i in range(fan)])


def preorder(node, out):
    out.append(node.v)
    for k in node.kids:
        preorder(k, out)
    return out


def echo_leaf(tag):
    got = []
    try:
        while True:
            v = yield (tag, len(got))
            got.append(v)
    except KeyError as e:
        return (tag, got, e.args)
    finally:
        got.append("closed")


def middle(tag):
    r = yield from echo_leaf(tag)
    yield ("middle-got", r)
    return r


def top(tag):
    r = yield from middle(tag)
    yield ("top-got", r)


class ShortChainTests(unittest.TestCase):
    def test_order(self):
        for depth in (1, 2, 3):
            t = tree(depth)
            want = preorder(t, [])
            for _ in range(ROUNDS // depth):
                self.assertEqual(list(t.walk()), want)

    def test_return_values(self):
        t = tree(2)
        size = len(preorder(t, []))
        for _ in range(ROUNDS):
            g = t.walk_counted()
            seen = []
            try:
                while True:
                    seen.append(next(g))
            except StopIteration as e:
                self.assertEqual(e.value, size)
            self.assertEqual(len(seen), size)

    def test_send_throw_through_chain(self):
        for i in range(ROUNDS):
            g = top(i)
            self.assertEqual(next(g), (i, 0))
            self.assertEqual(g.send("a"), (i, 1))
            self.assertEqual(g.send("b"), (i, 2))
            self.assertIsNotNone(g.gi_yieldfrom)
            self.assertIsNotNone(g.gi_yieldfrom.gi_yieldfrom)
            r = g.throw(KeyError("k"))
            self.assertEqual(r, ("middle-got", (i, ["a", "b", "closed"], ("k",))))
            self.assertEqual(next(g), ("top-got", (i, ["a", "b", "closed"], ("k",))))
            with self.assertRaises(StopIteration):
                next(g)

    def test_close_through_chain(self):
        for i in range(ROUNDS):
            g = top(i)
            next(g)
            g.send(1)
            g.close()
            self.assertIsNone(g.gi_frame)
            with self.assertRaises(StopIteration):
                next(g)

    def test_error_deep(self):
        def bad(k):
            yield k
            raise ValueError(k)

        def mid(k):
            yield from bad(k)

        def outer(k):
            yield -1
            yield from mid(k)

        for i in range(ROUNDS):
            g = outer(i)
            self.assertEqual(next(g), -1)
            self.assertEqual(next(g), i)
            with self.assertRaises(ValueError) as cm:
                next(g)
            self.assertEqual(cm.exception.args, (i,))

    def test_partial_walks(self):
        t = tree(3)
        want = preorder(t, [])
        for i in range(ROUNDS):
            k = i % len(want)
            g = t.walk()
            got = [next(g) for _ in range(k)]
            self.assertEqual(got, want[:k])
            g.close()


if __name__ == "__main__":
    unittest.main()
