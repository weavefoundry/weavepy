"""A forwarding wrapper's `f(*args, **kwargs)` with no keywords to pass,
whose callee is a small function evaluated in place once warm; every other
shape keeps the full call and its errors."""

import functools
import unittest

N = 400


def add(a, b):
    return a + b


def scaled(a, k=10):
    return a * k


def first(seq):
    return seq[0]


class Counter:
    def __init__(self):
        self.n = 0

    def bump(self, by):
        self.n += by
        return self.n

    def get(self, d):
        return self.n + d


def forward(f):
    def wrapper(*args, **kwargs):
        return f(*args, **kwargs)

    return wrapper


@functools.wraps(add)
def wrapped_add(*args, **kwargs):
    return add(*args, **kwargs)


f_add = forward(add)
f_scaled = forward(scaled)
f_first = forward(first)


class ForwardLeafTests(unittest.TestCase):
    def test_values(self):
        for i in range(N):
            self.assertEqual(f_add(i, 1), i + 1)
            self.assertEqual(wrapped_add(i, 2), i + 2)
            self.assertEqual(f_scaled(i), i * 10)
            self.assertEqual(f_scaled(i, 2), i * 2)
            self.assertEqual(f_scaled(i, k=3), i * 3)
            self.assertEqual(f_add("a", "b"), "ab")

    def test_errors(self):
        for i in range(N):
            with self.assertRaises(TypeError):
                f_add(i)
            with self.assertRaises(TypeError):
                f_add(i, 1, 2)
            with self.assertRaises(TypeError):
                f_add(i, None)
            with self.assertRaises(IndexError):
                f_first([])
            with self.assertRaises(TypeError):
                f_scaled(i, x=1)
        self.assertEqual(f_first([7]), 7)

    def test_bound_methods(self):
        c = Counter()
        bump, get = forward(c.bump), forward(c.get)
        for i in range(N):
            self.assertEqual(bump(1), i + 1)
            self.assertEqual(get(5), i + 6)
        self.assertEqual(c.n, N)

    def test_items_held_elsewhere(self):
        items = [object() for _ in range(3)]
        for _ in range(N):
            self.assertIs(f_first(items), items[0])
            self.assertIs(f_add(items, []) is items, False)


if __name__ == "__main__":
    unittest.main()
