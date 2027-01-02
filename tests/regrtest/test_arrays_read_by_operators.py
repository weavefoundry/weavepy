"""Operators, membership, and iteration of array.array, with its errors."""

import array
import unittest

A = array.array
CODES = "bBhHiIlLqQfd"


def same(a, b):
    return [a == b, a != b, a < b, a <= b, a > b, a >= b]


def has(a, v):
    return v in a


def grow(a, b):
    a += b
    return a


def times(a, b):
    return a * b


def back(a):
    out = []
    for x in reversed(a):
        out.append(x)
    return out


def read(a, k):
    try:
        return a[k]
    except (TypeError, IndexError) as e:
        return type(e).__name__, str(e)


class ArraysReadByOperators(unittest.TestCase):
    def test_compare_as_lists_do(self):
        rows = [[], [1], [1, 2], [1, 3], [2], [1, 2, 3], [0, 9]]
        for code in CODES:
            for x in rows:
                for y in rows:
                    got = [same(A(code, x), A(code, y)) for _ in range(40)]
                    self.assertEqual(got, [same(x, y)] * 40)

    def test_compare_across_codes(self):
        for _ in range(60):
            self.assertEqual(
                same(A("i", [1, 2]), A("d", [1.0, 2.0])),
                [True, False, False, True, False, True],
            )
            self.assertEqual(
                same(A("b", [-1]), A("Q", [2**64 - 1])),
                [False, True, True, True, False, False],
            )

    def test_signed_items_order_by_value(self):
        for _ in range(40):
            self.assertTrue(A("h", [-2]) < A("h", [1]))
            self.assertTrue(A("i", [256]) > A("i", [1]))
            self.assertTrue(A("H", [256]) > A("H", [255]))

    def test_nan_and_zeros(self):
        nan = float("nan")
        a = A("d", [nan])
        for _ in range(40):
            self.assertEqual(
                same(a, a), [False, True, False, False, False, False]
            )
            self.assertTrue(A("d", [0.0]) == A("d", [-0.0]))

    def test_other_operands(self):
        for _ in range(40):
            self.assertFalse(A("i", [1]) == [1])
            self.assertTrue(A("i", [1]) != (1,))
            with self.assertRaises(TypeError):
                A("i", [1]) < [1]

    def test_contains(self):
        class Any:
            def __eq__(self, other):
                return True

        a = A("i", [1, 2, 3])
        for _ in range(60):
            for v in (1, 3, 2.0, True):
                self.assertTrue(has(a, v))
            others = (4, "a", None, b"", (), [], {}, set(), 1.5, a, range(3))
            for v in others:
                self.assertFalse(has(a, v))
            self.assertTrue(has(a, Any()))
            self.assertFalse(has(A("i"), Any()))

    def test_count_index_remove(self):
        a = A("i", [1, 2, 1])
        for _ in range(40):
            self.assertEqual(a.count(1), 2)
            self.assertEqual(a.count("1"), 0)
            with self.assertRaises(ValueError):
                a.index("1")
            with self.assertRaises(ValueError):
                a.remove(None)
        self.assertEqual(a.tolist(), [1, 2, 1])

    def test_grow_in_place(self):
        for code in CODES:
            a = b = A(code)
            want = []
            for k in range(60):
                a = grow(a, A(code, [k % 100, 1]))
                want += [k % 100, 1]
            self.assertIs(a, b)
            self.assertEqual(a.tolist(), want)
            a = grow(a, a)
            self.assertEqual(a.tolist(), want + want)
        for _ in range(40):
            with self.assertRaises(TypeError):
                grow(A("i", [1]), A("d", [1.0]))
            with self.assertRaises(TypeError):
                grow(A("i", [1]), [1])

    def test_repeat(self):
        for code in CODES:
            a = A(code, [1, 2])
            for _ in range(60):
                self.assertEqual(times(a, 2).tolist(), [1, 2, 1, 2])
                self.assertEqual(times(3, a).tolist(), [1, 2] * 3)
                self.assertEqual(len(times(a, 0)), 0)
                self.assertEqual(len(times(-1, a)), 0)
                self.assertEqual(times(True, a), a)
                for bad in (1.5, "x", None, a):
                    with self.assertRaises(TypeError):
                        times(a, bad)
                    with self.assertRaises(TypeError):
                        times(bad, a)
            self.assertEqual(a.tolist(), [1, 2])

    def test_repeat_in_place(self):
        a = b = A("i", [1, 2])
        for _ in range(6):
            a *= 2
        self.assertIs(a, b)
        self.assertEqual(a.tolist(), [1, 2] * 64)
        n = 2
        n *= a
        self.assertEqual(len(n), 256)

    def test_repeat_by_subclass(self):
        class Own(A):
            def __mul__(self, n):
                return "mul", n

            def __rmul__(self, n):
                return "rmul", n

        o = Own("i", [1])
        for _ in range(60):
            self.assertEqual(times(o, 2), ("mul", 2))
            self.assertEqual(times(2, o), ("rmul", 2))

    def test_grow_exported(self):
        a = A("i", [1, 2])
        with memoryview(a):
            for _ in range(40):
                with self.assertRaises(BufferError):
                    grow(a, A("i", [3]))
        self.assertEqual(grow(a, A("i", [3])).tolist(), [1, 2, 3])

    def test_grow_subclass(self):
        class Mine(A):
            pass

        m = Mine("i", [1])
        for _ in range(40):
            self.assertIs(grow(m, A("i", [2])), m)
        self.assertEqual(len(m), 41)

    def test_reversed(self):
        for code in CODES:
            for n in range(5):
                a = A(code, range(n))
                for _ in range(20):
                    self.assertEqual(back(a), list(range(n))[::-1])
        it = reversed(A("i", [1, 2, 3]))
        self.assertEqual(next(it), 3)
        self.assertEqual(it.__length_hint__(), 2)
        self.assertEqual(list(it), [2, 1])
        self.assertEqual(list(it), [])

    def test_reversed_while_it_shrinks(self):
        for _ in range(40):
            a = A("i", range(6))
            seen = []
            for x in reversed(a):
                seen.append(x)
                if x == 4:
                    del a[:]
            self.assertEqual(seen, [5, 4])

    def test_reversed_big_items(self):
        a = A("Q", [1, 2**64 - 1, 3])
        for _ in range(40):
            self.assertEqual(back(a), [3, 2**64 - 1, 1])

    def test_bad_indices(self):
        a = A("i", [1, 2, 3])
        word = ("TypeError", "array indices must be integers")
        for _ in range(60):
            for k in ("zz", None, (), [], b"1"):
                self.assertEqual(read(a, k), word)
            self.assertEqual(
                read(a, 3), ("IndexError", "array index out of range")
            )
            self.assertEqual(read(a, -1), 3)


if __name__ == "__main__":
    unittest.main()
