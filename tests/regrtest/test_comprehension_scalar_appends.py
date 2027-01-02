"""List comprehensions of ints, floats and bools in loops long enough for
the loop tier, including lists that grow past their room, values that
change kind midway, and accumulators seen while the loop runs."""

import unittest

N = 3000


def ints(xs):
    return [x * 3 - 1 for x in xs]


def floats(xs):
    return [x * 0.5 for x in xs]


def bools(xs):
    return [x % 3 == 0 for x in xs]


def mixed(xs):
    return [x if x < N // 2 else float(x) for x in xs]


def nested(n):
    return [[j * i for j in range(4)] for i in range(n)]


class ScalarAppends(unittest.TestCase):
    def test_ints(self):
        for _ in range(5):
            r = ints(range(N))
            self.assertEqual(len(r), N)
            self.assertEqual(r[0], -1)
            self.assertEqual(r[-1], 3 * (N - 1) - 1)
            self.assertEqual(sum(r), sum(3 * x - 1 for x in range(N)))
            self.assertTrue(all(type(v) is int for v in r))

    def test_floats(self):
        for _ in range(5):
            r = floats(list(range(N)))
            self.assertEqual(r[7], 3.5)
            self.assertTrue(all(type(v) is float for v in r))

    def test_bools(self):
        for _ in range(5):
            r = bools(range(N))
            self.assertEqual(r.count(True), len(range(0, N, 3)))
            self.assertTrue(all(v is True or v is False for v in r))

    def test_kind_changes_midway(self):
        for _ in range(5):
            r = mixed(range(N))
            self.assertIs(type(r[0]), int)
            self.assertIs(type(r[-1]), float)
            self.assertEqual(r[N // 2], float(N // 2))

    def test_nested(self):
        for _ in range(5):
            r = nested(500)
            self.assertEqual(r[3], [0, 3, 6, 9])
            self.assertEqual(len(r), 500)

    def test_big_values(self):
        big = [2 ** 62 + i for i in range(N)]
        r = [x + x for x in big]
        self.assertEqual(r[-1], 2 * (2 ** 62 + N - 1))

    def test_with_condition(self):
        for _ in range(5):
            r = [x for x in range(N) if x % 7 == 0]
            self.assertEqual(r, list(range(0, N, 7)))


if __name__ == "__main__":
    unittest.main()
