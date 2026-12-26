"""Integer shifts and powers in hot loops: the same results as the plain
arithmetic they stand for, whatever the counts and exponents (zero, the
machine word's edges, wider than it, negative), with wide results, with
operands that change kind partway, and with the errors raised where
CPython raises them."""
import unittest


def shl_sum(n, a, c):
    t = 0
    for i in range(n):
        t ^= (a + i) << c
    return t


def shr_sum(n, a, c):
    t = 0
    for i in range(n):
        t ^= (a - i) >> c
    return t


def mix(n):
    h = 0
    for i in range(n):
        h = ((h << 5) ^ (h >> 2) ^ i) & 0xFFFFFFFF
    return h


def grow(n):
    x = 1
    for _ in range(n):
        x = x << 1
    return x


def shl_counts(n, counts):
    t = 0
    for i in range(n):
        t += i << counts[i % len(counts)]
    return t


def shr_counts(n, counts):
    t = 0
    for i in range(n):
        t += (i * 1000003) >> counts[i % len(counts)]
    return t


def pow_sum(n, e):
    t = 0
    for i in range(n):
        t += i ** e
    return t


def pow_base(n, b):
    t = 0
    for i in range(n):
        t += b ** (i & 15)
    return t


def pow_items(n, xs):
    t = 0
    for i in range(n):
        t += xs[i & 3] ** 2
    return t


def reciprocal_sum(n):
    t = 0.0
    for i in range(1, n):
        t += i ** -1
    return t


SIZES = (5, 700, 30000)


class Shifts(unittest.TestCase):
    def test_left_shift_is_times_a_power_of_two(self):
        for n in SIZES:
            for c in (0, 1, 7, 31, 62, 63, 64, 65, 200):
                p = 2 ** c
                for a in (3, -3, (1 << 62) - 5, -(1 << 62), -(1 << 63)):
                    want = 0
                    for i in range(n):
                        want ^= (a + i) * p
                    self.assertEqual(shl_sum(n, a, c), want, (n, a, c))

    def test_right_shift_is_floor_division(self):
        for n in SIZES:
            for c in (0, 1, 7, 31, 62, 63, 64, 65, 200):
                p = 2 ** c
                for a in (1 << 40, -(1 << 40), 5, -5, (1 << 63) - 1):
                    want = 0
                    for i in range(n):
                        want ^= (a - i) // p
                    self.assertEqual(shr_sum(n, a, c), want, (n, a, c))

    def test_hash_mix(self):
        for n in SIZES:
            h = 0
            for i in range(n):
                h = ((h * 32) ^ (h // 4) ^ i) % (1 << 32)
            self.assertEqual(mix(n), h)

    def test_result_grows_past_the_machine_word(self):
        for n in (1, 62, 63, 64, 65, 300):
            self.assertEqual(grow(n), 2 ** n)

    def test_negative_counts_raise(self):
        for n in SIZES:
            self.assertEqual(shl_counts(n, [1, 2]), sum(i * (2, 4)[i % 2] for i in range(n)))
            with self.assertRaises(ValueError):
                shl_counts(n, [1, 2, 3, -1])
            with self.assertRaises(ValueError):
                shr_counts(n, [1, 2, 3, -2])
            self.assertEqual(
                shr_counts(n, [0, 3, 70]),
                sum((i * 1000003) // (1, 8, 2 ** 70)[i % 3] for i in range(n)),
            )

    def test_other_operand_kinds(self):
        for n in SIZES:
            with self.assertRaises(TypeError):
                shl_sum(n, 1.5, 2)
            with self.assertRaises(TypeError):
                shr_sum(n, 3, "1")
            self.assertEqual(shl_counts(n, [True, False]), sum(i * (2, 1)[i % 2] for i in range(n)))


class Powers(unittest.TestCase):
    def test_power_is_repeated_multiplication(self):
        for n in SIZES:
            for e in (0, 1, 2, 3, 5, 13, 20, 64):
                want = 0
                for i in range(n):
                    p = 1
                    for _ in range(e):
                        p *= i
                    want += p
                self.assertEqual(pow_sum(n, e), want, (n, e))

    def test_bases(self):
        for n in SIZES:
            for b in (0, 1, -1, 2, -2, 3, 10, -7, 1 << 20, True):
                want = 0
                for i in range(n):
                    p = 1
                    for _ in range(i & 15):
                        p *= b
                    want += p
                got = pow_base(n, b)
                self.assertEqual(got, want, (n, b))
                self.assertIs(type(got), int)

    def test_negative_exponent_is_a_float(self):
        for n in SIZES:
            got = reciprocal_sum(n)
            self.assertIs(type(got), float)
            self.assertAlmostEqual(got, sum(1 / i for i in range(1, n)), places=9)

    def test_item_kinds(self):
        for n in SIZES:
            self.assertEqual(pow_items(n, [1, 2, 3, 4]), sum((1, 4, 9, 16)[i & 3] for i in range(n)))
            got = pow_items(n, [1.5, 2, 3, 4])
            self.assertIs(type(got), float)
            self.assertEqual(got, sum((2.25, 4, 9, 16)[i & 3] for i in range(n)))
            self.assertEqual(
                pow_items(n, [1 << 40, 2, True, 4]),
                sum((1 << 80, 4, 1, 16)[i & 3] for i in range(n)),
            )
            with self.assertRaises(TypeError):
                pow_items(n, [1, 2, "x", 4])


class ObjectItems(unittest.TestCase):
    def test_items_read_by_index_in_a_loop(self):
        names = ["a", "bc", "def", "g", "hi", "jkl", "m", "no"]
        rows = [[i, str(i)] for i in range(8)]

        def last_name(n):
            v = None
            for i in range(n):
                v = names[i & 7]
            return v

        def lengths(n):
            t = 0
            for i in range(n):
                t += len(names[i & 7]) + rows[i & 7][0]
            return t

        for n in SIZES:
            self.assertEqual(last_name(n), names[(n - 1) & 7])
            self.assertEqual(
                lengths(n), sum(len(names[i & 7]) + (i & 7) for i in range(n))
            )
        with self.assertRaises(IndexError):
            names.pop()
            last_name(30000)
        names.append("no")


if __name__ == "__main__":
    unittest.main()
