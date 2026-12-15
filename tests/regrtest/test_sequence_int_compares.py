"""Tuple and list comparisons over machine ints, mixed with bools, big
ints, floats and other items, in loops long enough for compiled code."""

import unittest


class IntSequenceCompares(unittest.TestCase):
    def test_equal_and_unequal(self):
        a = tuple(range(1000))
        b = tuple(range(1000))
        c = a[:500] + (-1,) + a[501:]
        for _ in range(300):
            self.assertTrue(a == b)
            self.assertFalse(a != b)
            self.assertFalse(a == c)
            self.assertTrue(a != c)
            self.assertTrue(list(a) == list(b))
            self.assertFalse(list(a) == list(c))

    def test_ordering(self):
        pairs = [((1, 2, 3), (1, 2, 4)), ((1, 5), (1, 2, 9)), ((-3,), (2,)), ((1, 2), (1, 2, 0)), ((2 ** 62, 1), (2 ** 62, 0))]
        for _ in range(300):
            for x, y in pairs:
                self.assertEqual(x < y, list(x) < list(y))
                self.assertEqual(x <= y, list(x) <= list(y))
                self.assertEqual(x > y, list(x) > list(y))
                self.assertEqual(x >= y, list(x) >= list(y))
        self.assertTrue((1, 2, 3) < (1, 2, 4))
        self.assertTrue((1, 5) > (1, 2, 9))
        self.assertTrue((1, 2) < (1, 2, 0))
        self.assertFalse((2 ** 62, 1) <= (2 ** 62, 0))

    def test_mixed_items(self):
        for _ in range(300):
            self.assertTrue((1, True, 2.0) == (1, 1, 2))
            self.assertTrue([0, False] == [False, 0])
            self.assertTrue((2 ** 70, 1) == (2 ** 70, 1))
            self.assertFalse((2 ** 70, 1) == (2 ** 70 + 1, 1))
            self.assertTrue((1, "a") < (1, "b"))
            self.assertTrue((1, 2.5) > (1, 2))
            with self.assertRaises(TypeError):
                (1, "a") < (1, 2)

    def test_eq_runs_python_after_ints(self):
        calls = []

        class E:
            def __eq__(self, other):
                calls.append(other)
                return True

        e = E()
        for _ in range(300):
            self.assertTrue((1, 2, e) == (1, 2, 5))
            self.assertTrue([1, 2, e] == [1, 2, 5])
        self.assertEqual(len(calls), 600)

    def test_different_lengths(self):
        for _ in range(300):
            self.assertFalse([1, 2] == [1, 2, 3])
            self.assertFalse((1, 2) == (1, 2, 3))
            self.assertTrue((1, 2) != (1, 2, 3))


if __name__ == "__main__":
    unittest.main()
