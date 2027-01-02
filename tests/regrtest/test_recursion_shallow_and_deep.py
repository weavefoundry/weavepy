"""Functions that call themselves: a few levels a call, and many."""

import sys
import unittest


def depth(n):
    if n <= 0:
        return 0
    return 1 + depth(n - 1)


def fib(n):
    if n < 2:
        return n
    return fib(n - 1) + fib(n - 2)


def gcd(a, b):
    if b == 0:
        return a
    return gcd(b, a % b)


def flatten(items, out):
    for item in items:
        if type(item) is list:
            flatten(item, out)
        else:
            out.append(item)
    return out


def leaves(tree):
    if type(tree) is not tuple:
        return 1
    return leaves(tree[0]) + leaves(tree[1])


def countdown(n, seen=()):
    if n == 0:
        return seen
    return countdown(n - 1, seen + (n,))


def even(n):
    return True if n == 0 else odd(n - 1)


def odd(n):
    return False if n == 0 else even(n - 1)


class Node:
    def __init__(self, value, *children):
        self.value = value
        self.children = children

    def total(self):
        return self.value + sum(c.total() for c in self.children)


class RecursionTests(unittest.TestCase):
    def test_base_cases_first(self):
        # Many calls that don't recurse at all, then some that do.
        for _ in range(3000):
            self.assertEqual(depth(0), 0)
            self.assertEqual(fib(1), 1)
            self.assertEqual(gcd(7, 0), 7)
        for n in (1, 5, 40, 300, 3, 0):
            self.assertEqual(depth(n), n)
        self.assertEqual([fib(n) for n in range(16)],
                         [0, 1, 1, 2, 3, 5, 8, 13, 21, 34, 55, 89, 144, 233,
                          377, 610])
        self.assertEqual(gcd(1071, 462), 21)

    def test_deep_first(self):
        def down(n):
            return 0 if n == 0 else 1 + down(n - 1)

        for _ in range(60):
            self.assertEqual(down(200), 200)
        for _ in range(3000):
            self.assertEqual(down(2), 2)
            self.assertEqual(down(0), 0)

    def test_other_types_later(self):
        for _ in range(2000):
            self.assertEqual(fib(4), 3)
        self.assertEqual(fib(4.0), 3.0)
        self.assertIs(type(fib(5.0)), float)
        self.assertEqual(fib(True), 1)
        with self.assertRaises(TypeError):
            fib("4")
        for _ in range(2000):
            self.assertEqual(gcd(2 ** 80, 2 ** 70), 2 ** 70)
            self.assertEqual(gcd(12, 18), 6)

    def test_containers(self):
        tree = (1, ((2, 3), (4, (5, 6))))
        for _ in range(2000):
            self.assertEqual(flatten([1, [2, 3], [4, [5]]], []),
                             [1, 2, 3, 4, 5])
            self.assertEqual(leaves(tree), 6)
            self.assertEqual(leaves(1), 1)
            self.assertEqual(countdown(3), (3, 2, 1))

    def test_methods_and_pairs(self):
        tree = Node(1, Node(2), Node(3, Node(4)))
        for _ in range(1500):
            self.assertEqual(tree.total(), 10)
            self.assertTrue(even(4))
            self.assertFalse(even(5))

    def test_rebound_while_warm(self):
        space = {}
        exec("def f(n):\n    return 0 if n <= 0 else 1 + f(n - 1)\n", space)
        f = space["f"]
        for _ in range(2000):
            self.assertEqual(f(3), 3)
        space["f"] = lambda n: 100
        self.assertEqual(f(3), 101)
        space["f"] = f
        self.assertEqual(f(3), 3)
        del space["f"]
        with self.assertRaises(NameError):
            f(3)
        self.assertEqual(f(0), 0)

    def test_limit(self):
        for _ in range(500):
            depth(2)
        old = sys.getrecursionlimit()
        sys.setrecursionlimit(200)
        try:
            for _ in range(20):
                with self.assertRaises(RecursionError):
                    depth(100000)
                self.assertEqual(depth(20), 20)
        finally:
            sys.setrecursionlimit(old)

    def test_raises_from_the_bottom(self):
        def dive(n):
            if n == 0:
                raise KeyError("bottom")
            return dive(n - 1)

        for n in (1, 2, 1, 30, 2) * 200:
            with self.assertRaises(KeyError) as caught:
                dive(n)
            self.assertEqual(caught.exception.args, ("bottom",))


if __name__ == "__main__":
    unittest.main()
