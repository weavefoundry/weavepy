"""Warm keyword calls of natives: pow(b, e, mod=m), sum(xs, start=s),
math.isclose(a, b, rel_tol=..., abs_tol=...), struct.unpack_from(fmt,
buf, offset=k) and itertools.batched(xs, n=..., strict=...), with the
results and errors CPython gives, including float totals, big ints,
bad tolerances and offsets, and None for an optional argument."""

import itertools
import math
import struct
import unittest

N = 500


class NativeKeywordCallTest(unittest.TestCase):
    def test_pow_mod(self):
        for i in range(N):
            self.assertEqual(pow(3, 4, mod=5), 1)
            self.assertEqual(pow(base=2, exp=10, mod=1000), 24)
            self.assertEqual(pow(7, i % 5, mod=-3), pow(7, i % 5, -3))
            self.assertEqual(pow(2, 100, mod=None), 2 ** 100)
            self.assertEqual(pow(2, 3, mod=10 ** 30), 8)
            self.assertEqual(pow(2.0, exp=3), 8.0)
        with self.assertRaises(ValueError):
            pow(3, 4, mod=0)
        with self.assertRaises(TypeError):
            pow(3.0, 4, mod=5)
        with self.assertRaises(TypeError):
            pow(3, 4, modulus=5)

    def test_sum_start(self):
        xs = [1, 2, 3]
        fs = [0.1, 0.2, 0.3]
        for i in range(N):
            self.assertEqual(sum(xs, start=10), 16)
            self.assertEqual(sum(xs, 10), 16)
            self.assertEqual(sum((), start=i), i)
            self.assertEqual(sum(fs, start=1), sum(fs, 1))
            self.assertEqual(sum([2 ** 62, 2 ** 62], start=2 ** 62), 3 * 2 ** 62)
            self.assertEqual(sum(xs, start=1.5), 7.5)
            self.assertEqual(sum([[1], [2]], start=[]), [1, 2])
        with self.assertRaises(TypeError):
            sum(["a"], start="")
        with self.assertRaises(TypeError):
            sum(xs, start="x")

    def test_isclose(self):
        for _ in range(N):
            self.assertTrue(math.isclose(1.0, 1.0000001, rel_tol=1e-6))
            self.assertFalse(math.isclose(1.0, 1.0001, rel_tol=1e-6))
            self.assertTrue(math.isclose(0.0, 1e-10, abs_tol=1e-9))
            self.assertFalse(math.isclose(0.0, 1e-10))
            self.assertTrue(math.isclose(1, 1, rel_tol=0))
            self.assertTrue(math.isclose(a=2, b=2.0000000001))
            self.assertTrue(math.isclose(1e300, 1e300, rel_tol=0.0, abs_tol=0.0))
            self.assertFalse(math.isclose(float("inf"), 1e308, abs_tol=float("inf")))
            self.assertFalse(math.isclose(float("nan"), float("nan"), rel_tol=1))
        with self.assertRaises(ValueError):
            math.isclose(1.0, 1.0, rel_tol=-1)
        with self.assertRaises(ValueError):
            math.isclose(1.0, 1.0, abs_tol=-0.5)
        with self.assertRaises(TypeError):
            math.isclose(1.0, 1.0, rel_tol="x")
        with self.assertRaises(TypeError):
            math.isclose(1.0, 2.0, 3.0)

    def test_unpack_from(self):
        data = b"\x01\x00\x02\x00\x03\x00"
        ba = bytearray(data)
        for i in range(N):
            self.assertEqual(struct.unpack_from("<HH", data, offset=0), (1, 2))
            self.assertEqual(struct.unpack_from("<HH", data, offset=2), (2, 3))
            self.assertEqual(struct.unpack_from("<H", ba, offset=4), (3,))
            self.assertEqual(struct.unpack_from("<H", memoryview(data), offset=-2), (3,))
            self.assertEqual(struct.unpack_from("<H", buffer=data, offset=i % 3 * 2)[0], i % 3 + 1)
        with self.assertRaises(struct.error):
            struct.unpack_from("<HH", data, offset=4)
        with self.assertRaises(TypeError):
            struct.unpack_from("<H", data, offset="0")

    def test_batched(self):
        xs = [1, 2, 3, 4, 5]
        for _ in range(N):
            self.assertEqual(list(itertools.batched(xs, n=2)), [(1, 2), (3, 4), (5,)])
            self.assertEqual(list(itertools.batched(xs, 5, strict=True)), [(1, 2, 3, 4, 5)])
            self.assertEqual(list(itertools.batched(iterable=xs, n=3)), [(1, 2, 3), (4, 5)])
            self.assertEqual(list(itertools.batched(xs[:4], n=2, strict=True)), [(1, 2), (3, 4)])
        with self.assertRaises(ValueError):
            list(itertools.batched(xs, n=2, strict=True))
        with self.assertRaises(ValueError):
            itertools.batched(xs, n=0)
        with self.assertRaises(TypeError):
            itertools.batched(xs, 2, n=2)
        self.assertEqual(list(itertools.batched(xs, 2, strict=0)), [(1, 2), (3, 4), (5,)])


if __name__ == "__main__":
    unittest.main()
