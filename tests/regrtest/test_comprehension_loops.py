"""List comprehensions of every loop shape, hot enough to compile: several
clauses, one in another, over ranges, lists, pairs and constant tuples; with
values that stop the compiled loop halfway, and errors out of it."""

import unittest

N = 300
BIG = 1 << 62


def hot(f, *args, n=N):
    for _ in range(n):
        r = f(*args)
    return r


def squares(n):
    return [i * i for i in range(n)]


def counted_down(a, b, c):
    return [i for i in range(a, b, c)], [i + 1 for i in range(a, b, -3)]


def bounds(xs):
    return [xs[i] - xs[i - 1] for i in range(1, len(xs))]


def filtered(n, k):
    return [i for i in range(n) if i % k == 0]


def two_clauses(n, m):
    return [i * m + j for i in range(n) for j in range(m)]


def triangle(n):
    return [i - j for i in range(n) for j in range(i) if (i + j) % 2]


def three_clauses(n):
    return [i + j * k for i in range(n) for j in range(3) for k in range(j, 4)]


def flat(rows):
    return [x for row in rows for x in row]


def flat_strs(words):
    return [c for w in words for c in w if c != "a"]


def table(n, m):
    return [[i * j for j in range(m)] for i in range(n)]


def rows_of(n, m, v):
    return [[v] * m for _ in range(n)]


def transposed(m):
    return [[row[i] for row in m] for i in range(len(m[0]))]


def sums(xs, ys):
    return [x + y for x, y in zip(xs, ys)]


def weighted(xs):
    return [i * x for i, x in enumerate(xs)], [i - x for i, x in enumerate(xs, 5)]


def pairs(ps):
    return [a * b for a, b in ps]


def steps(y, x):
    return [(y + dy) * 10 + x + dx for dy, dx in ((0, 1), (1, 0), (0, -1), (-1, 0))]


def ones(n):
    return [k * n for k in (3, 1, 2)]


def around(n):
    return n + sum([i for i in range(n)]) * len([0.5 for _ in range(n)])


def then_used(n):
    a = [i * 2 for i in range(n)]
    t = 0
    for k in range(n):
        t += a[k]
    return t


def name_again(n):
    a = [i * 2 for i in range(n)]
    t = 0
    for i in range(n):
        t += a[i]
    return t, i


def shadowed(ys, r):
    return [[x for x in r][0] + x for x in ys]


def shadowed_after(ys, r):
    return [[x * 2 for x in r] for x in ys], [len([x for x in r]) * 100 + x for x in ys]


def inner_uses_outer(n):
    return [[i + j for j in range(i)] for i in range(n)]


def two_of_a_name(n):
    a = [i for i in range(n)]
    b = [i + 1 for i in range(n)]
    return a, b


def walrus(n):
    r = [(last := i) for i in range(n)]
    return r, last


def tuples(xs):
    return [(x, x + 1) for x in xs]


def triples(xs, s):
    return [(s, x, None) for x in xs]


def quads(xs):
    return [(x, x, x, x) for x in xs]


def texts(ws):
    return [w.upper() for w in ws]


def divided(xs, k):
    return [x // (x - k) for x in xs]


def divided_nested(n, k):
    return [i // (j - k) for i in range(n) for j in range(5)]


def left_bound(n):
    i = "kept"
    r = [i for i in range(n)]
    return r, i


def names_after(n):
    r = [i + j for i in range(n) for j in range(2)]
    return sorted(locals())


class Odd:
    def __init__(self, v):
        self.v = v

    def __add__(self, o):
        return ("add", self.v, o)

    def __radd__(self, o):
        return ("radd", self.v, o)

    def __mul__(self, o):
        return ("mul", self.v, o)


class ComprehensionLoops(unittest.TestCase):
    def test_ranges(self):
        self.assertEqual(hot(squares, 30), [i**2 for i in list(range(30))])
        self.assertEqual(squares(0), [])
        self.assertEqual(squares(-3), [])
        want = [20, 16, 12, 8, 4], [21, 18, 15, 12, 9, 6, 3]
        self.assertEqual(hot(counted_down, 20, 0, -4), want)
        with self.assertRaisesRegex(ValueError, "must not be zero"):
            counted_down(1, 2, 0)
        self.assertEqual(hot(bounds, [3, 1, 4, 1, 5]), [-2, 3, -3, 4])
        self.assertEqual(bounds([]), [])
        self.assertEqual(bounds([1.5, 2.0, BIG]), [0.5, float(BIG)])
        self.assertEqual(hot(filtered, 20, 6), [0, 6, 12, 18])
        with self.assertRaises(ZeroDivisionError):
            filtered(20, 0)

    def test_range_of_big_ints(self):
        hot(squares, 30)
        n = (1 << 32) + 2
        got = [i * i for i in range(n - 4, n)]
        self.assertEqual(got, [(n - 4 + k) ** 2 for k in list(range(4))])

        def tail(a, b):
            return [i * i for i in range(a, b)]

        hot(tail, 5, 30)
        self.assertEqual(tail(n - 4, n), got)
        self.assertEqual(tail(BIG * 4, BIG * 4 + 2), [(BIG * 4) ** 2, (BIG * 4 + 1) ** 2])

    def test_clauses(self):
        self.assertEqual(hot(two_clauses, 5, 7), list(range(35)))
        self.assertEqual(two_clauses(0, 7), [])
        self.assertEqual(two_clauses(7, 0), [])
        want = []
        for i in list(range(9)):
            for j in list(range(i)):
                if (i + j) % 2:
                    want.append(i - j)
        self.assertEqual(hot(triangle, 9), want)
        want = []
        for i in list(range(4)):
            for j in (0, 1, 2):
                for k in list(range(j, 4)):
                    want.append(i + j * k)
        self.assertEqual(hot(three_clauses, 4), want)

    def test_flat(self):
        self.assertEqual(hot(flat, [[1, 2], [], [3], [4, 5, 6]]), [1, 2, 3, 4, 5, 6])
        self.assertEqual(flat([[1, 2], [3.5], ["x", None]]), [1, 2, 3.5, "x", None])
        self.assertEqual(flat([(1, 2), {3: 4}, "ab", range(2)]), [1, 2, 3, "a", "b", 0, 1])
        with self.assertRaisesRegex(TypeError, "not iterable"):
            flat([[1], 2])
        self.assertEqual(hot(flat_strs, ["abc", "", "aa", "xay"]), list("bcxy"))
        self.assertEqual(flat_strs(["\u00e9a\u4e2d", ["a", "bb"]]), ["\u00e9", "\u4e2d", "bb"])

    def test_nested(self):
        t = hot(table, 4, 5)
        self.assertEqual(t, [[0] * 5, [0, 1, 2, 3, 4], [0, 2, 4, 6, 8], [0, 3, 6, 9, 12]])
        self.assertEqual(len({id(r) for r in t}), 4)
        self.assertEqual(table(0, 5), [])
        self.assertEqual(table(3, 0), [[], [], []])
        self.assertEqual(hot(inner_uses_outer, 4), [[], [1], [2, 3], [3, 4, 5]])
        m = [[1, 2, 3], [4, 5, 6]]
        self.assertEqual(hot(transposed, m), [[1, 4], [2, 5], [3, 6]])
        self.assertEqual(transposed([[1, "a"], [2.5, None]]), [[1, 2.5], ["a", None]])
        with self.assertRaises(IndexError):
            transposed([[1, 2, 3], [4, 5]])

    def test_repeated_rows(self):
        r = hot(rows_of, 3, 4, 0)
        self.assertEqual(r, [[0] * 4] * 3)
        r[0][0] = 9
        self.assertEqual(r, [[9, 0, 0, 0], [0, 0, 0, 0], [0, 0, 0, 0]])
        self.assertEqual(hot(rows_of, 2, 0, 1), [[], []])
        self.assertEqual(rows_of(2, -1, 1), [[], []])
        o = Odd(1)
        r = hot(rows_of, 2, 3, o)
        self.assertTrue(all(x is o for row in r for x in row))
        self.assertEqual(hot(rows_of, 2, 3, "ab"), [["ab"] * 3] * 2)
        self.assertEqual(rows_of(1, 2, 1.5), [[1.5, 1.5]])
        self.assertEqual(rows_of(1, 2, None), [[None, None]])
        self.assertEqual(rows_of(1, 2, True), [[True, True]])

    def test_repeat_leaves_others(self):
        def f(n):
            a = [1, 2]
            b = a * n
            c = [a, 3] * n
            return a, b, c

        a, b, c = hot(f, 3)
        self.assertEqual(a, [1, 2])
        self.assertEqual(b, [1, 2, 1, 2, 1, 2])
        self.assertEqual(c, [a, 3] * 3)
        self.assertTrue(c[0] is a and c[2] is a)

        def g(n):
            return n * [4, 5.5, "x"], [[]] * n

        x, y = hot(g, 2)
        self.assertEqual(x, [4, 5.5, "x", 4, 5.5, "x"])
        self.assertTrue(y[0] is y[1])

    def test_zip_and_enumerate(self):
        self.assertEqual(hot(sums, [1, 2, 3], [10, 20, 30, 40]), [11, 22, 33])
        self.assertEqual(sums([1, 2.5, "a"], [1, 1, "b"]), [2, 3.5, "ab"])
        self.assertEqual(sums([1, BIG, BIG], [1, BIG, BIG * 4]), [2, BIG * 2, BIG * 5])
        self.assertEqual(sums(iter([1, 2]), (3, 4)), [4, 6])
        self.assertEqual(sums([1, Odd(7)], [Odd(8), 2]), [("radd", 8, 1), ("add", 7, 2)])
        with self.assertRaises(TypeError):
            sums([1, 2, None], [1, 2, 3])
        self.assertEqual(hot(weighted, [5, 6, 7]), ([0, 6, 14], [0, 0, 0]))
        self.assertEqual(weighted([]), ([], []))
        self.assertEqual(weighted((1.5, 2)), ([0.0, 2], [3.5, 4]))

    def test_pairs(self):
        self.assertEqual(hot(pairs, [(1, 2), (3, 4)]), [2, 12])
        self.assertEqual(pairs([(1, 2), [3, 1.5], ("ab", 2)]), [2, 4.5, "abab"])
        with self.assertRaisesRegex(ValueError, "too many values to unpack"):
            pairs([(1, 2), (1, 2, 3)])
        with self.assertRaisesRegex(ValueError, "not enough values to unpack"):
            pairs([(1, 2), (1,)])
        self.assertEqual(hot(steps, 3, 4), [35, 44, 33, 24])
        self.assertEqual(steps(0.5, 1), [7.0, 16.0, 5.0, -4.0])
        self.assertEqual(hot(ones, 4), [12, 4, 8])
        self.assertEqual(ones("ab"), ["ababab", "ab", "abab"])

    def test_values_below(self):
        self.assertEqual(hot(around, 5), 5 + 10 * 5)
        self.assertEqual(around(0), 0)
        self.assertEqual(hot(then_used, 6), 30)
        self.assertEqual(hot(name_again, 6), (30, 5))

    def test_names(self):
        self.assertEqual(hot(shadowed, [1, 2, 3], [10, 20]), [11, 12, 13])
        want = [[20, 40]] * 3, [201, 202, 203]
        self.assertEqual(hot(shadowed_after, [1, 2, 3], [10, 20]), want)
        self.assertEqual(hot(two_of_a_name, 3), ([0, 1, 2], [1, 2, 3]))
        self.assertEqual(hot(walrus, 4), ([0, 1, 2, 3], 3))
        self.assertEqual(hot(left_bound, 3), ([0, 1, 2], "kept"))
        self.assertEqual(hot(names_after, 3), ["n", "r"])

    def test_tuples(self):
        self.assertEqual(hot(tuples, [1, 2]), [(1, 2), (2, 3)])
        self.assertEqual(tuples([1.5, BIG * 2 - 1]), [(1.5, 2.5), (BIG * 2 - 1, BIG * 2)])
        self.assertEqual(hot(triples, [1, 2], "s"), [("s", 1, None), ("s", 2, None)])
        self.assertEqual(hot(quads, [1, 2]), [(1, 1, 1, 1), (2, 2, 2, 2)])
        r = tuples(list(range(5000)))
        self.assertEqual(r[4999], (4999, 5000))
        self.assertEqual(len({id(t) for t in r}), 5000)
        self.assertEqual(hot(texts, ["a", "bc", "\u00df"]), ["A", "BC", "SS"])

    def test_errors_inside(self):
        self.assertEqual(hot(divided, [1, 2, 3], 9), [-1, -1, -1])
        try:
            divided([1, 2, 3], 2)
        except ZeroDivisionError as e:
            line = e.__traceback__.tb_next.tb_lineno
        self.assertEqual(line, divided.__code__.co_firstlineno + 1)
        want = [i // (j - 9) for i in (0, 1, 2) for j in (0, 1, 2, 3, 4)]
        self.assertEqual(hot(divided_nested, 3, 9), want)
        for k in range(5):
            with self.assertRaises(ZeroDivisionError):
                divided_nested(3, k)
        self.assertEqual(divided_nested(3, 9), want)

    def test_overflow_inside(self):
        def f(n, k):
            return [i * k + j for i in range(n) for j in range(2)]

        self.assertEqual(hot(f, 4, 3), [0, 1, 3, 4, 6, 7, 9, 10])
        want = [0, 1, BIG, BIG + 1, BIG * 2, BIG * 2 + 1, BIG * 3, BIG * 3 + 1]
        self.assertEqual(f(4, BIG), want)

        def g(n, k):
            return ["x", [[j * k for j in range(3)] for i in range(n)], n]

        hot(g, 3, 5)
        self.assertEqual(g(2, BIG), ["x", [[0, BIG, BIG * 2]] * 2, 2])

    def test_changed_builtin(self):
        def f(n):
            return [i for i in range(n)]

        hot(f, 5)
        g = f.__globals__
        g["range"] = lambda n: [n, n]
        try:
            self.assertEqual(f(5), [5, 5])
        finally:
            del g["range"]
        self.assertEqual(f(3), [0, 1, 2])

    def test_long_once(self):
        # (Taken over halfway through its first run.)
        n = 60000
        a = [i + j for i in range(n // 2) for j in (0, 1)]
        self.assertEqual(len(a), n)
        self.assertEqual(sum(a), sum(list(range(n // 2))) * 2 + n // 2)
        b = [[i, i] for i in range(n)]
        self.assertEqual(b[-1], [n - 1, n - 1])


if __name__ == "__main__":
    unittest.main()
