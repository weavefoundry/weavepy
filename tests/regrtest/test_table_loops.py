"""Loops over nested lists and constant tuples, hot enough to compile:
values, errors, and what a loop leaves behind when it stops halfway."""

import unittest

N = 400


def hot(f, *args, n=N):
    for _ in range(n):
        r = f(*args)
    return r


def neighbours(g, h, w):
    out = [[0] * w for _ in range(h)]
    for y in range(h):
        for x in range(w):
            c = 0
            for dy in (-1, 0, 1):
                for dx in (-1, 0, 1):
                    if dy or dx:
                        ny = y + dy
                        nx = x + dx
                        if 0 <= ny < h and 0 <= nx < w:
                            c += g[ny][nx]
            out[y][x] = c
    return out


def steps(y, x):
    t = 0
    for dy, dx in ((0, 1), (1, 0), (0, -1), (-1, 0)):
        t = t * 3 + (y + dy) * 5 + (x + dx)
    return t


def weights(n):
    t = 0.0
    for i in range(n):
        for w, k in ((0.5, 1), (0.25, 2), (0.125, 3)):
            t += w * (i + k)
    return t


def flags(n):
    t = 0
    for i in range(n):
        for f in (True, False, True):
            if f:
                t += i
    return t


def broken_out(n, stop):
    seen = []
    for i in range(n):
        for d in (5, 7, 11, 13):
            if d * i == stop:
                break
        else:
            d = 0
        seen.append(d)
    return seen


def last_value(n):
    for i in range(n):
        for d in (3, 4, 9):
            pass
    return d


def big_step(n, by):
    t = 0
    for i in range(n):
        for d in (1, 2, 3, 4):
            t += d * by
    return t


def rows_of(n, m):
    return [[0] * m for _ in range(n)]


def rows_of_floats(n, m):
    return [[0.5] * m for _ in range(n)]


def fill(n, m):
    dp = [[0] * (m + 1) for _ in range(n + 1)]
    for i in range(1, n + 1):
        for j in range(1, m + 1):
            dp[i][j] = dp[i - 1][j - 1] + i * j
    return dp


def grow(n):
    rows = []
    t = 0
    for i in range(n):
        row = [i]
        row.append(i + 1)
        rows.append(row)
        t += rows[i][1]
    return t, len(rows)


def add_all(g, h, w, v):
    for y in range(h):
        for x in range(w):
            g[y][x] += v
    return g


def add_up(g, h, w):
    t = 0
    for y in range(h):
        for x in range(w):
            t += g[y][x]
    return t


def back(g, n):
    t = 0
    for i in range(1, n + 1):
        for j in range(1, n + 1):
            t = t * 3 % 1000003 + g[-i][-j]
    return t


def product(a, b, n):
    c = [[0.0] * n for _ in range(n)]
    for i in range(n):
        for j in range(n):
            s = 0.0
            for k in range(n):
                s += a[i][k] * b[k][j]
            c[i][j] = s
    return c


def edit(a, b):
    prev = list(range(len(b) + 1))
    for i, x in enumerate(a, 1):
        cur = [i]
        for j, y in enumerate(b, 1):
            cur.append(min(prev[j] + 1, cur[j - 1] + 1, prev[j - 1] + (x != y)))
        prev = cur
    return prev[-1]


def bounds(xs, i):
    return list(range(xs[i], xs[i + 1] * 2 + 1))


def sums(w, v, cap):
    best = [0] * (cap + 1)
    for i in range(len(w)):
        for c in range(cap, w[i] - 1, -1):
            best[c] = max(best[c], best[c - w[i]] + v[i])
    return best[cap]


class ConstantTuples(unittest.TestCase):
    def test_neighbours(self):
        g = [[(x * 3 + y * 5) % 7 < 3 for x in range(6)] for y in range(5)]
        g = [[int(v) for v in row] for row in g]
        want = []
        for y in range(5):
            row = []
            for x in range(6):
                row.append(
                    sum(
                        g[b][a]
                        for b in range(max(0, y - 1), min(5, y + 2))
                        for a in range(max(0, x - 1), min(6, x + 2))
                    )
                    - g[y][x]
                )
            want.append(row)
        self.assertEqual(hot(neighbours, g, 5, 6), want)

    def test_pairs(self):
        t = 0
        for a, b in [(0, 1), (1, 0), (0, -1), (-1, 0)]:
            t = t * 3 + (4 + a) * 5 + (9 + b)
        self.assertEqual(hot(steps, 4, 9, n=3000), t)

    def test_numbers_of_other_types(self):
        self.assertEqual(hot(weights, 20), 0.875 * 190 + 20 * 1.375)
        self.assertEqual(hot(flags, 30), 870)

    def test_leaving_early(self):
        got = hot(broken_out, 30, 35)
        self.assertEqual(got[5], 7)
        self.assertEqual(got[7], 5)
        self.assertEqual(sum(got), 12)
        self.assertEqual(hot(last_value, 40), 9)

    def test_overflow_inside(self):
        # An int past 64 bits sends the loop elsewhere between two items.
        self.assertEqual(hot(big_step, 40, 3), 1200)
        big = 1 << 60
        self.assertEqual(big_step(40, big), 400 * big)
        self.assertEqual(big_step(40, 0.5), 200.0)

    def test_errors_inside(self):
        self.assertEqual(hot(big_step, 40, 3), 1200)
        with self.assertRaises(TypeError):
            big_step(40, None)
        self.assertEqual(big_step(2, 1), 20)

    def test_a_generator(self):
        def g(n):
            for i in range(n):
                for d in (1, 10, 100):
                    yield d * i

        for _ in range(50):
            got = list(g(20))
        self.assertEqual(got, [d * i for i in range(20) for d in [1, 10, 100]])


class NestedLists(unittest.TestCase):
    def test_rows_are_separate(self):
        rows = hot(rows_of, 5, 3)
        self.assertEqual(rows, [[0, 0, 0]] * 5)
        rows[0][1] = 9
        self.assertEqual(rows[1], [0, 0, 0])
        self.assertEqual(len({id(r) for r in rows}), 5)
        self.assertEqual(hot(rows_of, 3, 0), [[], [], []])
        self.assertEqual(rows_of(3, -2), [[], [], []])
        self.assertEqual(rows_of(0, 4), [])
        self.assertEqual(hot(rows_of_floats, 2, 2), [[0.5, 0.5], [0.5, 0.5]])
        with self.assertRaises(TypeError):
            rows_of(2, "x")

    def test_fill(self):
        dp = hot(fill, 6, 7)
        self.assertEqual(dp[0], [0] * 8)
        self.assertEqual(dp[6][7], sum((6 - k) * (7 - k) for k in range(6)))
        self.assertEqual(dp[2][1], 2)

    def test_grow(self):
        self.assertEqual(hot(grow, 50), (1275, 50))

    def test_aliased_rows(self):
        row = [1, 2, 3]
        g = [row, row, [5, 6, 7]]
        hot(add_all, [[0] * 3 for _ in range(3)], 3, 3, 1)
        self.assertIs(add_all(g, 3, 3, 10), g)
        self.assertEqual(g, [[21, 22, 23], [21, 22, 23], [15, 16, 17]])
        self.assertIs(g[0], g[1])

    def test_past_the_end(self):
        g = [[1, 2, 3], [4, 5, 6]]
        self.assertEqual(hot(add_up, g, 2, 3), 21)
        with self.assertRaisesRegex(IndexError, "list index out of range"):
            add_up(g, 3, 3)
        with self.assertRaisesRegex(IndexError, "list index out of range"):
            add_up(g, 2, 4)
        with self.assertRaisesRegex(IndexError, "list index out of range"):
            add_up([[1, 2, 3], [4, 5]], 2, 3)
        h = [[0, 0], [0]]
        with self.assertRaises(IndexError):
            add_all(h, 2, 2, 1)
        self.assertEqual(h, [[1, 1], [1]])

    def test_negative_indices(self):
        g = [[y * 4 + x for x in range(4)] for y in range(4)]
        want = 0
        for v in range(15, -1, -1):
            want = want * 3 % 1000003 + v
        self.assertEqual(hot(back, g, 4), want)
        with self.assertRaises(IndexError):
            back(g, 5)

    def test_rows_of_other_types(self):
        self.assertEqual(hot(add_up, [[1, 2], [3, 4]], 2, 2), 10)
        self.assertEqual(add_up([[1, 2], [3.5, 4]], 2, 2), 10.5)
        self.assertEqual(add_up([[1, 2], (3, 4)], 2, 2), 10)
        self.assertEqual(add_up([[1, 2], {0: 3, 1: 4}], 2, 2), 10)
        self.assertEqual(add_up([[1, True], [3, 1 << 70]], 2, 2), 5 + (1 << 70))
        with self.assertRaises(TypeError):
            add_up([[1, 2], [3, None]], 2, 2)
        with self.assertRaises(TypeError):
            add_up([[1, 2], None], 2, 2)
        g = [[1, 2], [3.5, 4]]
        self.assertEqual(add_all(g, 2, 2, 1), [[2, 3], [4.5, 5]])
        big = [[(1 << 63) - 1, 0]]
        self.assertEqual(add_all(big, 1, 2, 1), [[1 << 63, 1]])

    def test_a_row_that_contains_itself(self):
        g = [[1, 2], [3, 4]]
        hot(add_up, g, 2, 2)
        g[0][0] = g
        with self.assertRaises(TypeError):
            add_up(g, 2, 2)

    def test_product(self):
        a = [[float(i * j + 1) for j in range(5)] for i in range(5)]
        want = [
            [sum(a[i][k] * a[k][j] for k in range(5)) for j in range(5)]
            for i in range(5)
        ]
        self.assertEqual(hot(product, a, a, 5), want)
        with self.assertRaises(IndexError):
            product(a, a[:4], 5)


class Bounds(unittest.TestCase):
    def test_edit_distance(self):
        self.assertEqual(hot(edit, "kitten", "sitting"), 3)
        self.assertEqual(hot(edit, "", "abc"), 3)
        self.assertEqual(edit("abc", ""), 3)
        self.assertEqual(edit([1, 2, 3], [1, 3]), 1)

    def test_list_of_a_computed_range(self):
        xs = [2, 3, 5]
        self.assertEqual(hot(bounds, xs, 0, n=3000), [2, 3, 4, 5, 6])
        self.assertEqual(bounds(xs, 1), list(range(3, 11)))
        with self.assertRaises(IndexError):
            bounds(xs, 2)
        with self.assertRaisesRegex(TypeError, "cannot be interpreted"):
            bounds([1.5, 2], 0)
        with self.assertRaisesRegex(TypeError, "cannot be interpreted"):
            bounds([1, 2.5], 0)
        self.assertEqual(bounds([1 << 70, 1], 0), [])

    def test_once_each(self):
        calls = []

        class Ints(list):
            def __getitem__(self, i):
                calls.append(i)
                return list.__getitem__(self, i)

        hot(bounds, [1, 2], 0, n=3000)
        self.assertEqual(bounds(Ints([1, 2]), 0), [1, 2, 3, 4])
        self.assertEqual(calls, [0, 1])

    def test_knapsack(self):
        self.assertEqual(hot(sums, [3, 4, 5], [30, 50, 60], 8), 90)
        self.assertEqual(sums([3, 9, 5], [30, 500, 60], 8), 90)
        with self.assertRaises(TypeError):
            sums([3, None], [1, 2], 8)
        with self.assertRaises(TypeError):
            sums([3, 2.5], [1, 2], 8)


if __name__ == "__main__":
    unittest.main()
