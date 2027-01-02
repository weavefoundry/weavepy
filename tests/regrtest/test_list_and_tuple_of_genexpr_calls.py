"""list() and tuple() of generator expressions in warmed functions.

Plain bodies, bodies whose later items need a call (so a native drain
stops partway and the rest resumes), errors partway, a finally clause,
an outer variable changed between calls, and a generator someone else
holds, each against the result CPython gives.
"""

import unittest

N = 600


def twice(x):
    return x * 2


class Boom(Exception):
    pass


def check(x):
    if x == 3:
        raise Boom(x)
    return x


class ListOfGenexpr(unittest.TestCase):
    def test_plain(self):
        t = (1, 2, 3)
        for i in range(N):
            self.assertEqual(list(x + i for x in t), [1 + i, 2 + i, 3 + i])
            self.assertEqual(tuple(x * x for x in t if x != 2), (1, 9))
            self.assertEqual(list(x for x in ()), [])
            self.assertEqual(list(c.upper() for c in "ab"), ["A", "B"])

    def test_calls_partway(self):
        xs = list(range(6))
        for _ in range(N):
            self.assertEqual(list(x if x < 3 else twice(x) for x in xs), [0, 1, 2, 6, 8, 10])
            self.assertEqual(tuple(twice(x) if x > 3 else x for x in xs), (0, 1, 2, 3, 8, 10))
            self.assertEqual(list(x if x < 3 else x ** 40 for x in xs)[2:4], [2, 3 ** 40])
            self.assertEqual(list(x if x < 2 else str(x) * 2 for x in xs), [0, 1, "22", "33", "44", "55"])
            self.assertEqual(tuple(1.0 / x if x else 0.0 for x in xs)[:3], (0.0, 1.0, 0.5))

    def test_error_partway(self):
        for _ in range(N):
            with self.assertRaises(Boom):
                list(check(x) for x in range(5))
            with self.assertRaises(ZeroDivisionError):
                list(10 // (2 - x) for x in range(4))

    def test_finally(self):
        log = []

        def body(xs):
            try:
                for x in xs:
                    yield x
            finally:
                log.append("done")

        for _ in range(N):
            log.clear()
            self.assertEqual(list(y for y in body([1, 2])), [1, 2])
            self.assertEqual(log, ["done"])

    def test_outer_variable(self):
        for k in range(N):
            self.assertEqual(list(x * k for x in (1, 2)), [k, 2 * k])

    def test_held_generator(self):
        for _ in range(N):
            g = (x for x in range(4))
            self.assertEqual(next(g), 0)
            self.assertEqual(list(g), [1, 2, 3])
            g2 = (x for x in range(3))
            self.assertEqual(tuple(g2), (0, 1, 2))
            self.assertEqual(list(g2), [])


if __name__ == "__main__":
    unittest.main()
