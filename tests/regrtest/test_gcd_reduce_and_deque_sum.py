"""math.gcd through reduce and in loops, and sum() of deques, warmed.

gcd of machine ints, negative and zero, past 2**63, bools and wrong types;
sum() of a deque of ints, floats, mixed and overflowing values, with a
start, after rotation through a maxlen, and of a subclass that iterates
itself.
"""

import collections
import functools
import math
import unittest

N = 600


class Gcd(unittest.TestCase):
    def test_reduce(self):
        for _ in range(N):
            self.assertEqual(functools.reduce(math.gcd, [120, 84, 36, 48, 60]), 12)
            self.assertEqual(functools.reduce(math.gcd, [-12, 18], 0), 6)
            self.assertEqual(functools.reduce(math.gcd, (0, 0)), 0)

    def test_values(self):
        big = -(2 ** 63)
        for _ in range(N):
            self.assertEqual(math.gcd(-4, 6), 2)
            self.assertEqual(math.gcd(), 0)
            self.assertEqual(math.gcd(7), 7)
            self.assertEqual(math.gcd(-7), 7)
            self.assertEqual(math.gcd(big, 0), 2 ** 63)
            self.assertEqual(type(math.gcd(big, 0)), int)
            self.assertEqual(math.gcd(big, big + 1), 1)
            self.assertEqual(math.gcd(2 ** 70, 2 ** 65), 2 ** 65)
            self.assertEqual(math.gcd(True, 4), 1)
            self.assertEqual(math.gcd(12, 18, 27), 3)
            with self.assertRaises(TypeError):
                math.gcd(1.5, 3)
            with self.assertRaises(TypeError):
                functools.reduce(math.gcd, [4, "6"])


class DequeSum(unittest.TestCase):
    def test_numbers(self):
        d = collections.deque(maxlen=4)
        expect = []
        for i in range(N):
            d.append(i)
            expect.append(i)
            del expect[:-4]
            self.assertEqual(sum(d), sum(expect))
            self.assertEqual(sum(d, 10), sum(expect) + 10)
        f = collections.deque([0.1] * 10)
        for _ in range(N):
            self.assertEqual(sum(f), sum([0.1] * 10))
            self.assertEqual(sum(collections.deque([1, 2.5, True])), 4.5)
            self.assertEqual(sum(collections.deque([2 ** 62, 2 ** 62, 2 ** 62])), 3 * 2 ** 62)
            self.assertEqual(sum(collections.deque()), 0)
            self.assertEqual(sum(collections.deque([1, 2]), 0.5), 3.5)

    def test_rotation_and_left_ops(self):
        d = collections.deque(range(10))
        for i in range(N):
            d.rotate(3)
            d.appendleft(d.pop())
            d.popleft()
            d.append(i)
            self.assertEqual(sum(d), sum(list(d)))

    def test_non_numbers(self):
        class V:
            def __init__(self, v):
                self.v = v

            def __radd__(self, other):
                return other + self.v

        for _ in range(N):
            self.assertEqual(sum(collections.deque([1, V(2), 3])), 6)
            self.assertEqual(sum(collections.deque([[1], [2]]), []), [1, 2])
            with self.assertRaises(TypeError):
                sum(collections.deque(["a", "b"]))

    def test_subclass_iter(self):
        class Rev(collections.deque):
            def __iter__(self):
                return iter([100])

        class Plain(collections.deque):
            pass

        r, p = Rev([1, 2]), Plain([1, 2])
        for _ in range(N):
            self.assertEqual(sum(r), 100)
            self.assertEqual(sum(p), 3)


if __name__ == "__main__":
    unittest.main()
