"""`except` clauses whose bodies only do arithmetic on locals.

A clause that never looks at its exception (`except KeyError: missed += 1`)
may run without the exception being built or pushed. Its arithmetic must
give the full operation's answer: ints that overflow into big ints, floats,
mixed operands, operands with their own `__iadd__`, strings, and locals
stored twice or returned from the clause, run long enough to compile.
"""

import unittest

N = 20000


def count_misses(d, n):
    missed = 0
    for i in range(n):
        try:
            d[i]
        except KeyError:
            missed += 1
    return missed


def overflow(start, n):
    t = start
    for i in range(n):
        try:
            raise ValueError
        except ValueError:
            t += 1
    return t


def products(n):
    t = 1
    for i in range(n):
        try:
            raise ValueError
        except ValueError:
            t = t * 3
    return t


def floats(n):
    t = 0.0
    for i in range(n):
        try:
            raise ValueError
        except ValueError:
            t += 0.5
            t -= 0.25
    return t


def mixed(n):
    t = 0
    for i in range(n):
        try:
            raise ValueError
        except ValueError:
            t += 0.5
    return t


class Acc:
    def __init__(self):
        self.n = 0

    def __iadd__(self, k):
        self.n += k
        return self


def own_iadd(n):
    acc = Acc()
    for i in range(n):
        try:
            raise ValueError
        except ValueError:
            acc += 2
    return acc.n


def strings(n):
    s = ""
    for i in range(n):
        try:
            raise ValueError
        except ValueError:
            s += "x"
    return len(s)


def twice(n):
    a = 0
    b = 0
    for i in range(n):
        try:
            raise ValueError
        except ValueError:
            a += 1
            b = a
            a = a + b
            b = 1 - b
    return a, b


def returning(d, k, base):
    try:
        return d[k]
    except KeyError:
        return base * 2 - 1


def unmatched(n):
    t = 0
    for i in range(n):
        try:
            try:
                raise IndexError
            except KeyError:
                t += 100
        except IndexError:
            t -= 1
    return t


class BlindArithmeticTests(unittest.TestCase):
    def test_count(self):
        d = {i: i for i in range(0, N, 4)}
        self.assertEqual(count_misses(d, N), N - len(d))

    def test_overflow_to_big_int(self):
        start = 2**63 - N // 2
        self.assertEqual(overflow(start, N), start + N)
        self.assertEqual(overflow(-(2**63), N), -(2**63) + N)

    def test_products_grow(self):
        self.assertEqual(products(200), 3**200)
        self.assertEqual(products(N) % 1000003, pow(3, N, 1000003))

    def test_floats(self):
        self.assertEqual(floats(N), N * 0.25)

    def test_mixed_int_float(self):
        r = mixed(N)
        self.assertIs(type(r), float)
        self.assertEqual(r, N * 0.5)

    def test_own_iadd(self):
        self.assertEqual(own_iadd(N), 2 * N)

    def test_strings(self):
        self.assertEqual(strings(N), N)

    def test_stored_twice(self):
        a = b = 0
        for _ in range(N):
            a += 1
            b = a
            a = a + b
            b = 1 - b
        self.assertEqual(twice(N), (a, b))

    def test_returning(self):
        d = {0: 7}
        for i in range(N):
            self.assertEqual(returning(d, i % 3, i), 7 if i % 3 == 0 else 2 * i - 1)

    def test_unmatched_clause_skipped(self):
        self.assertEqual(unmatched(N), -N)


if __name__ == "__main__":
    unittest.main()
