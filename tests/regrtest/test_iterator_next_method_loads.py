"""`it.__next__()` and `it.__iter__()` method calls in hot loops.

Native iterators (`enumerate`, `iter(list)`, `reversed`), the `map`,
`filter` and `zip` adapters, and `itertools` objects must load their
methods as CPython does: the bound form's `__self__` is the iterator,
exhaustion raises StopIteration, errors from the source propagate, and
a subclass's own `__next__` wins.
"""

import itertools
import unittest

L = list(range(20))


class Zip2(zip):
    def __next__(self):
        return ("sub",) + super().__next__()


class IteratorNextMethodLoads(unittest.TestCase):
    def test_native_iterators(self):
        for i in range(3000):
            self.assertEqual(enumerate(L).__next__(), (0, 0))
            self.assertEqual(iter(L).__next__(), 0)
            self.assertEqual(reversed(L).__next__(), 19)
            it = enumerate(L, i)
            self.assertIs(it.__iter__(), it)
            self.assertEqual(it.__next__(), (i, 0))

    def test_adapters(self):
        for i in range(3000):
            self.assertEqual(zip(L, L).__next__(), (0, 0))
            self.assertEqual(map(abs, [-i]).__next__(), i)
            self.assertEqual(filter(None, [0, i + 1]).__next__(), i + 1)
            m = map(str, L)
            self.assertIs(m.__iter__(), m)

    def test_itertools(self):
        c = itertools.cycle("ab")
        n = itertools.count(5, 2)
        for i in range(3000):
            self.assertEqual(c.__next__(), "ab"[i % 2])
            self.assertEqual(n.__next__(), 5 + 2 * i)
            self.assertEqual(itertools.islice(L, 3, None).__next__(), 3)
            self.assertEqual(itertools.chain([i], L).__next__(), i)

    def test_bound_itertools_next(self):
        c = itertools.cycle([1, 2, 3])
        nc = c.__next__
        k = itertools.compress("abcdef", [1, 0, 1, 0, 1, 0] * 1000)
        nk = k.__next__
        r = itertools.repeat("x", 2500)
        nr = r.__next__
        got = []
        for i in range(2500):
            self.assertEqual(nc(), i % 3 + 1)
            self.assertEqual(nr(), "x")
            if i < 3:
                got.append(nk())
        self.assertEqual(got, ["a", "c", "e"])
        with self.assertRaises(StopIteration):
            nk()
        with self.assertRaises(StopIteration):
            nr()
        a, b = itertools.tee(iter(L))
        na = a.__next__
        self.assertEqual([na() for _ in range(5)], [0, 1, 2, 3, 4])
        self.assertEqual(b.__next__(), 0)

    def test_bound_self(self):
        for _ in range(1000):
            for it in (enumerate(L), iter(L), zip(L), map(abs, L),
                       itertools.cycle(L), itertools.count()):
                self.assertIs(it.__next__.__self__, it)
                self.assertIs(it.__iter__.__self__, it)

    def test_exhaustion_and_errors(self):
        def bad(x):
            if x == 3:
                raise KeyError(x)
            return x

        for _ in range(2000):
            it = zip([1], [2])
            self.assertEqual(it.__next__(), (1, 2))
            with self.assertRaises(StopIteration):
                it.__next__()
            e = enumerate([])
            with self.assertRaises(StopIteration):
                e.__next__()
            m = map(bad, [3])
            with self.assertRaises(KeyError):
                m.__next__()
            r = itertools.islice(L, 0)
            with self.assertRaises(StopIteration):
                r.__next__()

    def test_mixed_receivers_at_one_site(self):
        its = [zip(L), map(abs, L), itertools.count(), enumerate(L),
               iter(L), filter(None, L), itertools.cycle([7])]
        want = [(0,), 0, 0, (0, 0), 0, 1, 7]
        for _ in range(500):
            fresh = [zip(L), map(abs, L), itertools.count(), enumerate(L),
                     iter(L), filter(None, L), itertools.cycle([7])]
            self.assertEqual([it.__next__() for it in fresh], want)
        self.assertEqual(len(its), len(want))

    def test_subclass_override(self):
        for _ in range(3000):
            self.assertEqual(Zip2(L, L).__next__(), ("sub", 0, 0))


if __name__ == "__main__":
    unittest.main()
