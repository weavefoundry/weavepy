"""Loops that walk a linked structure (`n = n.next`): the same results
whichever tier runs them, with slotted and dict-backed nodes, with typed
work and calls in the body, across `None` ends, cycles cut by a counter,
and nodes replaced while walking."""

import unittest


class SNode:
    __slots__ = ("v", "nxt")

    def __init__(self, v, nxt):
        self.v = v
        self.nxt = nxt


class DNode:
    def __init__(self, v, nxt):
        self.v = v
        self.nxt = nxt

    def weight(self):
        return self.v * 2 + 1


class Tree:
    __slots__ = ("key", "left", "right")

    def __init__(self, key):
        self.key = key
        self.left = None
        self.right = None


def build(cls, n):
    head = None
    for i in range(n):
        head = cls(i, head)
    return head


def total(head):
    t = 0
    n = head
    while n is not None:
        t += n.v
        n = n.nxt
    return t


def length(head):
    c = 0
    while head is not None:
        c += 1
        head = head.nxt
    return c


def last(head):
    while head.nxt is not None:
        head = head.nxt
    return head


def weighted(head):
    t = 0.0
    n = head
    while n is not None:
        t += n.weight() * 0.5
        t -= n.v % 3
        t += (n.v * n.v) % 7
        n = n.nxt
    return t


def insert(root, key):
    if root is None:
        return Tree(key)
    n = root
    while True:
        if key < n.key:
            if n.left is None:
                n.left = Tree(key)
                return root
            n = n.left
        else:
            if n.right is None:
                n.right = Tree(key)
                return root
            n = n.right


def depth_of(root, key):
    d = 0
    n = root
    while n is not None and n.key != key:
        n = n.left if key < n.key else n.right
        d += 1
    return d if n is not None else -1


class LinkedWalkTests(unittest.TestCase):
    def test_sums_and_lengths(self):
        for cls in (SNode, DNode):
            head = build(cls, 200)
            for _ in range(400):
                self.assertEqual(total(head), 199 * 200 // 2)
                self.assertEqual(length(head), 200)
                self.assertEqual(last(head).v, 0)
            self.assertEqual(total(None), 0)
            self.assertEqual(length(None), 0)

    def test_typed_work_and_calls(self):
        head = build(DNode, 150)
        want = sum((2 * v + 1) * 0.5 - v % 3 + (v * v) % 7 for v in range(150))
        for _ in range(300):
            self.assertEqual(weighted(head), want)

    def test_mixed_node_kinds(self):
        head = None
        for i in range(100):
            head = (SNode if i % 2 else DNode)(i, head)
        for _ in range(400):
            self.assertEqual(total(head), 4950)

    def test_field_that_stops_being_a_node(self):
        head = build(SNode, 50)
        for _ in range(300):
            self.assertEqual(total(head), 1225)
        head.nxt.nxt.nxt = 5
        with self.assertRaises(AttributeError):
            total(head)
        head.nxt.nxt.nxt = None
        self.assertEqual(total(head), 49 + 48 + 47)

    def test_cycle_cut_by_counter(self):
        a = SNode(1, None)
        b = SNode(2, a)
        a.nxt = b
        for _ in range(50):
            n, t, steps = a, 0, 0
            while n is not None and steps < 1001:
                t += n.v
                n = n.nxt
                steps += 1
            self.assertEqual(t, 1 * 501 + 2 * 500)

    def test_relink_while_walking(self):
        for _ in range(200):
            head = build(SNode, 20)
            n, seen = head, []
            while n is not None:
                seen.append(n.v)
                if n.v == 10:
                    n.nxt = n.nxt.nxt
                n = n.nxt
            self.assertEqual(seen, [v for v in range(19, -1, -1) if v != 9])

    def test_tree_descent(self):
        root = None
        keys = [(i * 37) % 101 for i in range(101)]
        for k in keys:
            root = insert(root, k)
        for _ in range(100):
            self.assertEqual(depth_of(root, keys[0]), 0)
            self.assertEqual(depth_of(root, 1000), -1)
            self.assertTrue(all(depth_of(root, k) >= 0 for k in keys))


if __name__ == "__main__":
    unittest.main()
