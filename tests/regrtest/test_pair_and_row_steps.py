"""Loops over pairs and over rows, stepped by compiled code."""

import unittest


def total(pairs):
    t = 0
    for a, b in pairs:
        t += a * b
    return t


def halves(pairs):
    return [a + b for a, b in pairs]


def seconds(pairs):
    out = []
    for a, b in pairs:
        out.append(b)
    return out


def items_total(d):
    t = 0
    for k, v in d.items():
        t += k * v
    return t


def transposed(rows):
    return [[r[i] for r in rows] for i in range(len(rows[0]))]


def columns(rows, n):
    t = []
    for i in range(n):
        s = 0
        for r in rows:
            s += r[i]
        t.append(s)
    return t


def hot(f, *args):
    for _ in range(400):
        r = f(*args)
    return r


class PairSteps(unittest.TestCase):
    def setUp(self):
        self.ints = [(i, i + 1) for i in range(50)]
        self.floats = [(i * 0.5, i + 0.25) for i in range(50)]
        hot(total, self.ints)
        hot(halves, self.ints)
        hot(seconds, self.ints)

    def test_numbers(self):
        want = sum(i * (i + 1) for i in range(50))
        self.assertEqual(total(self.ints), want)
        self.assertEqual(total(tuple(self.ints)), want)
        self.assertEqual(total(iter(self.ints)), want)
        self.assertEqual(total(p for p in self.ints), want)
        self.assertEqual(halves(self.floats), [i * 1.5 + 0.25 for i in range(50)])
        self.assertEqual(total([]), 0)

    def test_other_kinds_part_way(self):
        ints = self.ints
        self.assertEqual(halves(ints[:9] + [("a", "b")] + ints[:1])[8:], [17, "ab", 1])
        self.assertEqual(halves(ints[:3] + [(1, 0.5), (0.5, 1), (True, 1)]), [1, 3, 5, 1.5, 1.5, 2])
        big = 1 << 63
        self.assertEqual(halves([(1, 2), (big, 1), (big - 1, 1)]), [3, big + 1, big])
        self.assertIs(seconds([(1, 2), (1, True)])[1], True)
        self.assertIsNone(seconds([(1, 2), (1, None)])[1])
        self.assertEqual(halves(ints[:2] + [[3, 4], "ab", range(2)]), [1, 3, 7, "ab", 1])

    def test_wrong_lengths(self):
        for bad, text in [((1,), "not enough"), ((1, 2, 3), "too many"), ((), "not enough")]:
            with self.assertRaisesRegex(ValueError, text):
                total(self.ints + [bad])
        with self.assertRaisesRegex(TypeError, "cannot unpack non-iterable int object"):
            total(self.ints + [4])

    def test_source_that_changes(self):
        def grow(pairs):
            n = 0
            for a, b in pairs:
                n += b
                if a and len(pairs) < 60:
                    pairs.append((a - 1, 1))
            return n

        def shrink(pairs):
            n = 0
            for a, b in pairs:
                n += a
                pairs.pop()
            return n

        for f in grow, shrink:
            for _ in range(400):
                source = [(i, 2) for i in range(30)]
                got = f(source)
            want = [(i, 2) for i in range(30)]
            n = i = 0
            while i < len(want):
                a, b = want[i]
                i += 1
                if f is grow:
                    n += b
                    if a and len(want) < 60:
                        want.append((a - 1, 1))
                else:
                    n += a
                    want.pop()
            self.assertEqual((got, source), (n, want))

    def test_iterator_left_where_it_stood(self):
        def until(pairs, stop):
            it = iter(pairs)
            for a, b in it:
                if a == stop:
                    break
            return it

        for _ in range(400):
            it = until(self.ints, 20)
        self.assertEqual(next(it), (21, 22))

    def test_items_of_dictionaries(self):
        d = {i: i + 1 for i in range(50)}
        self.assertEqual(hot(items_total, d), sum(i * (i + 1) for i in range(50)))
        self.assertEqual(items_total({2: 1.5, True: 2}), 5.0)
        self.assertEqual(items_total({}), 0)

        def grows(d):
            for k, v in d.items():
                if k == 40:
                    d[k + 1000] = v

        for _ in range(400):
            with self.assertRaisesRegex(RuntimeError, "changed size during iteration"):
                grows(dict(d))


class RowSteps(unittest.TestCase):
    def test_many_rows(self):
        for n in 3, 16, 31, 32, 33, 70:
            rows = [[i * 100 + j for j in range(12)] for i in range(n)]
            want = [[i * 100 + j for i in range(n)] for j in range(12)]
            self.assertEqual(hot(transposed, rows), want)
            self.assertEqual(hot(columns, rows, 12), [sum(c) for c in want])

    def test_rows_that_change_places(self):
        a, b, c = [1, 2, 3], [10, 20, 30], [100, 200, 300]
        self.assertEqual(hot(columns, [a, b, c], 3), [111, 222, 333])
        self.assertEqual(columns([c, a, a], 3), [102, 204, 306])
        self.assertEqual(columns([a, [0.5] * 3], 3), [1.5, 2.5, 3.5])

        def turned(rows):
            seen = []
            for i in range(6):
                for r in rows:
                    seen.append(r[0])
                rows.append(rows.pop(0))
            return seen

        for _ in range(400):
            got = turned([a, b, c])
        self.assertEqual(got, [1, 10, 100, 10, 100, 1, 100, 1, 10] * 2)

    def test_rows_replaced_as_the_loop_runs(self):
        def replaced(rows):
            t = 0
            for i in range(8):
                for r in rows:
                    t += r[0]
                rows[i % 3] = [t]
            return t

        def plain(rows):
            t = i = 0
            while i < 8:
                t += sum(r[0] for r in rows)
                rows[i % 3] = [t]
                i += 1
            return t

        for _ in range(400):
            got = replaced([[1], [2], [3]])
        self.assertEqual(got, plain([[1], [2], [3]]))


if __name__ == "__main__":
    unittest.main()
