"""Generators whose bodies start by building a builtin (`range(n)`,
`zip(a, b)`, `enumerate(xs)`, `tuple(xs)`, `type(x)`), made and run many
times so their steps are hot: every consumer gets the same items, an
argument the constructor rejects raises from the generator's own frame,
an operand that dies at the call is finalized before the next item, and
arguments of other shapes (an `__index__` object, a bool, an int past 64
bits) build what they build anywhere else."""
import gc
import sys
import traceback
import unittest

ROUNDS = 400
LOG = []


class Noted:
    def __init__(self, name):
        self.name = name

    def __del__(self):
        LOG.append(self.name)


class Idx:
    def __init__(self, n):
        self.n = n

    def __index__(self):
        return self.n


def counts(n):
    for i in range(n):
        yield i


def pairs(a, b):
    for x, y in zip(a, b):
        yield x + y


def numbered(xs):
    for i, x in enumerate(xs):
        yield i * x


def frozen(xs):
    t = tuple(xs)
    yield len(t)
    yield t


def kinds(n):
    for i in range(n):
        yield type(Noted(i)).__name__
        LOG.append("after %d" % i)


def spans(lo, hi):
    for i in range(lo, hi):
        yield i


class GeneratorConstructorsTest(unittest.TestCase):
    def setUp(self):
        LOG.clear()

    def test_range_bodies_under_each_consumer(self):
        for r in range(ROUNDS):
            n = r % 7
            want = [i for i in range(n)]
            self.assertEqual(list(counts(n)), want)
            self.assertEqual(sum(counts(n)), sum(want))
            got = []
            for v in counts(n):
                got.append(v)
            self.assertEqual(got, want)
            it = counts(n)
            if n:
                self.assertEqual(next(it), 0)
            self.assertEqual(list(it), want[1:])

    def test_two_argument_ranges(self):
        for r in range(ROUNDS):
            lo, hi = r % 5 - 2, r % 9
            self.assertEqual(list(spans(lo, hi)), list(range(lo, hi)))

    def test_zip_and_enumerate_bodies(self):
        for r in range(ROUNDS):
            a = list(range(r % 6))
            b = [10 * x for x in range(r % 4)]
            self.assertEqual(list(pairs(a, b)), [x + y for x, y in zip(a, b)])
            self.assertEqual(list(pairs("ab", "cd")), ["ac", "bd"])
            self.assertEqual(list(numbered(a)), [i * x for i, x in enumerate(a)])

    def test_tuple_body(self):
        for r in range(ROUNDS):
            xs = list(range(r % 5))
            self.assertEqual(list(frozen(xs)), [len(xs), tuple(xs)])
            self.assertEqual(list(frozen("hey")), [3, ("h", "e", "y")])

    def test_other_argument_shapes(self):
        for _ in range(ROUNDS):
            self.assertEqual(list(counts(Idx(3))), [0, 1, 2])
            self.assertEqual(list(counts(True)), [0])
            big = list(spans(2**70, 2**70 + 2))
            self.assertEqual(big, [2**70, 2**70 + 1])

    def test_rejected_argument_raises_from_the_body(self):
        for _ in range(ROUNDS):
            try:
                list(counts("3"))
            except TypeError as e:
                frames = traceback.extract_tb(e.__traceback__)
                self.assertIn("counts", [f.name for f in frames])
            else:
                self.fail("range('3') built")
            with self.assertRaises(TypeError):
                list(pairs(1, [2]))

    def test_operand_dies_before_the_next_item(self):
        for r in range(ROUNDS // 8):
            LOG.clear()
            got = []
            for name in kinds(3):
                got.append(name)
                got.append(list(LOG))
            gc.collect()
            self.assertEqual(got[0::2], ["Noted"] * 3)
            if sys.implementation.name in ("cpython", "weavepy"):
                self.assertEqual(got[1], [0])
                self.assertEqual(got[3], [0, "after 0", 1])
                self.assertEqual(got[5], [0, "after 0", 1, "after 1", 2])


if __name__ == "__main__":
    unittest.main()
