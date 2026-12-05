"""`a[i]`, `a[i] = v` and `len(a)` of an `array.array` in hot loops.

The fast paths read the array's buffer where the instance holds it. They
must agree with the general protocol on every typecode, on negative and
out-of-range indexes, on values that don't fit, on an array that grows or
shrinks between reads, and on a subclass.
"""

import array
import unittest


class ArraySubscriptBorrow(unittest.TestCase):
    def test_reads_every_typecode(self):
        for code in "bBhHiIlLqQfd":
            a = array.array(code, [1, 2, 3, 4, 5])
            total = 0
            for _ in range(2000):
                total += a[0] + a[-1] + a[2] + len(a)
            self.assertEqual(total, 2000 * (1 + 5 + 3 + 5), code)

    def test_writes_and_reads_back(self):
        a = array.array("i", range(10))
        for k in range(3000):
            a[k % 10] = k
            a[-1] = -k
            self.assertEqual(a[k % 10] if k % 10 != 9 else k, k)
        self.assertEqual(a[-1], -2999)
        self.assertEqual(len(a), 10)
        d = array.array("d", [0.0] * 4)
        for k in range(2000):
            d[k % 4] = k / 2
        self.assertEqual(d.tolist(), [998.0, 998.5, 999.0, 999.5])

    def test_out_of_range(self):
        a = array.array("i", [1, 2, 3])
        for i in (3, 4, -4, 10**6, -(10**6)):
            for _ in range(200):
                with self.assertRaises(IndexError):
                    a[i]
                with self.assertRaises(IndexError):
                    a[i] = 0
        self.assertEqual(a.tolist(), [1, 2, 3])

    def test_values_that_dont_fit(self):
        a = array.array("b", [0, 0])
        for _ in range(200):
            with self.assertRaises(OverflowError):
                a[0] = 200
            with self.assertRaises(TypeError):
                a[1] = "x"
            with self.assertRaises(TypeError):
                a[1] = 1.5
        self.assertEqual(a.tolist(), [0, 0])
        u = array.array("B", [0])
        for _ in range(200):
            with self.assertRaises(OverflowError):
                u[0] = -1
        self.assertEqual(u[0], 0)

    def test_resized_between_reads(self):
        a = array.array("l")
        n = 0
        for k in range(3000):
            a.append(k)
            n += 1
            self.assertEqual(a[-1], k)
            self.assertEqual(len(a), n)
            if k % 7 == 0:
                first = a[0]
                a.pop(0)
                n -= 1
                self.assertEqual(len(a), n)
                if n:
                    self.assertEqual(a[0], first + 1)
        self.assertEqual(a[-1], 2999)
        self.assertEqual(a[0], 3000 - n)

    def test_subclass(self):
        class Arr(array.array):
            pass

        class Indexed(array.array):
            def __getitem__(self, i):
                return "own"

            def __len__(self):
                return 99

        a = Arr("h", [4, 5, 6])
        b = Indexed("h", [4, 5, 6])
        for _ in range(2000):
            self.assertEqual(a[1] + a[-1] + len(a), 14)
            self.assertEqual(b[1], "own")
            self.assertEqual(len(b), 99)

    def test_non_int_index(self):
        class Idx:
            def __index__(self):
                return 1

        a = array.array("i", [7, 8, 9])
        for _ in range(500):
            self.assertEqual(a[True], 8)
            self.assertEqual(a[Idx()], 8)
            self.assertEqual(a[1:], array.array("i", [8, 9]))
            with self.assertRaises(TypeError):
                a["1"]


if __name__ == "__main__":
    unittest.main()
