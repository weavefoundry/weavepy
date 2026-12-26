"""`for` loops over tuples step in compiled code as loops over lists do
(ints, objects, empty and nested tuples, shared iterators, breaks), and a
slice subscript goes straight to the slice lane, a contiguous list slice
copying its run: every shape matches a first-principles reference."""

import unittest

N = 300


class Box:
    def __init__(self, v):
        self.v = v


INTS = tuple(range(12))
MIXED = (1, "a", 2.5, None, (3, 4), [5], Box(6), True, 2**70, b"x")
PAIRS = tuple((i, str(i)) for i in range(6))


def reference(seq, start, stop, step):
    n = len(seq)
    step = 1 if step is None else step
    if step > 0:
        lo = 0 if start is None else (max(start + n, 0) if start < 0 else min(start, n))
        hi = n if stop is None else (max(stop + n, 0) if stop < 0 else min(stop, n))
        idx = list(range(lo, hi, step))
    else:
        lo = n - 1 if start is None else (max(start + n, -1) if start < 0 else min(start, n - 1))
        hi = -1 if stop is None else (max(stop + n, -1) if stop < 0 else min(stop, n - 1))
        idx = list(range(lo, hi, step))
    return [seq[i] for i in idx]


BOUNDS = (None, 0, 1, 3, 7, 12, 50, -1, -3, -12, -50)


class TupleLoops(unittest.TestCase):
    def test_int_items(self):
        for _ in range(N):
            total = 0
            for x in INTS:
                total += x
        self.assertEqual(total, 66)

    def test_mixed_items_keep_identity(self):
        for _ in range(N):
            seen = []
            for x in MIXED:
                seen.append(x)
        self.assertEqual(len(seen), len(MIXED))
        self.assertTrue(all(a is b for a, b in zip(seen, MIXED)))

    def test_empty_and_single(self):
        for _ in range(N):
            for x in ():
                self.fail("no items")
            got = [x for x in (7,)]
        self.assertEqual(got, [7])

    def test_nested_and_unpacking(self):
        for _ in range(N):
            out = []
            for a, b in PAIRS:
                for c in (a, b):
                    out.append(c)
            flat = [x for pair in PAIRS for x in pair]
            cross = [(a, b) for a in (1, 2, 3) for b in ("x", "y")]
        self.assertEqual(out, flat)
        self.assertEqual(flat, [0, "0", 1, "1", 2, "2", 3, "3", 4, "4", 5, "5"])
        self.assertEqual(cross, [(1, "x"), (1, "y"), (2, "x"), (2, "y"), (3, "x"), (3, "y")])

    def test_break_continue_else(self):
        for _ in range(N):
            hit = None
            for x in INTS:
                if x % 2:
                    continue
                if x == 6:
                    hit = x
                    break
            else:
                self.fail("the loop broke")
            for x in INTS:
                pass
            else:
                hit += 1
        self.assertEqual(hit, 7)

    def test_shared_iterator_resumes(self):
        for _ in range(N):
            it = iter(INTS)
            first = []
            for x in it:
                first.append(x)
                if x == 4:
                    break
            rest = [x for x in it]
            again = [x for x in it]
        self.assertEqual((first, rest, again), ([0, 1, 2, 3, 4], [5, 6, 7, 8, 9, 10, 11], []))

    def test_temporaries_and_long_tuples(self):
        long = tuple(range(1000))
        for _ in range(20):
            total = 0
            for x in tuple(range(50)):
                total += x
            for x in long:
                total += x
            for b in (Box(1), Box(2), Box(3)):
                total += b.v
        self.assertEqual(total, 1225 + 499500 + 6)

    def test_tuple_subclass_and_namedtuple(self):
        from collections import namedtuple

        class T(tuple):
            pass

        P = namedtuple("P", "x y z")
        for _ in range(N):
            a = [v for v in T((1, 2, 3))]
            b = [v for v in P(4, 5, 6)]
        self.assertEqual((a, b), ([1, 2, 3], [4, 5, 6]))

    def test_generator_over_tuple(self):
        def walk(t):
            for x in t:
                yield x * 2

        for _ in range(N):
            got = list(walk(INTS[:5]))
        self.assertEqual(got, [0, 2, 4, 6, 8])


class SliceRoutes(unittest.TestCase):
    def check(self, seq, wrap):
        for start in BOUNDS:
            for stop in BOUNDS:
                want = wrap(reference(seq, start, stop, None))
                for _ in range(3):
                    got = seq[start:stop]
                self.assertEqual(got, want, (start, stop))
                self.assertIs(type(got), type(seq))
        for step in (2, 3, -1, -2):
            for start in (None, 2, -2):
                for stop in (None, 9, -9):
                    self.assertEqual(seq[start:stop:step], wrap(reference(seq, start, stop, step)), (start, stop, step))

    def test_lists(self):
        self.check(list(range(12)), list)

    def test_tuples(self):
        self.check(tuple(range(12)), tuple)

    def test_strings_and_bytes(self):
        self.check("abcdefghijkl", "".join)
        self.check(b"abcdefghijkl", bytes)
        self.check(bytearray(b"abcdefghijkl"), bytearray)

    def test_list_slices_are_copies(self):
        xs = [[i] for i in range(8)]
        for _ in range(N):
            a, b, c = xs[:], xs[2:5], xs[-3:]
        self.assertIsNot(a, xs)
        self.assertEqual(a, xs)
        self.assertTrue(all(p is q for p, q in zip(b, xs[2:5])))
        a.append(1)
        b[0].append(9)
        self.assertEqual((len(xs), xs[2], c[-1]), (8, [2, 9], [7]))

    def test_hot_constant_slices(self):
        xs = list(range(20))
        total = 0
        for i in range(N * 10):
            total += len(xs[:]) + len(xs[::2]) + xs[-3:][0] + xs[2:8][-1] + len(xs[5:2])
        self.assertEqual(total, N * 10 * (20 + 10 + 17 + 7 + 0))

    def test_temporaries(self):
        for i in range(N):
            a = list(range(i % 7 + 3))[1:-1]
            b = (str(i) * 4)[1:3]
            c = sorted([3, 1, 2])[:2]
            d = tuple(range(6))[i % 3 :]
        self.assertEqual((a, b, c, d), (list(range((N - 1) % 7 + 3))[1:-1], str(N - 1)[1:] and (str(N - 1) * 4)[1:3], [1, 2], tuple(range(6))[(N - 1) % 3 :]))

    def test_bad_slices_raise(self):
        xs = [1, 2, 3]
        for _ in range(5):
            with self.assertRaises(ValueError):
                xs[::0]
            with self.assertRaises(TypeError):
                xs["a":]
            with self.assertRaises(TypeError):
                xs[1.5:]

    def test_index_objects_and_subclasses(self):
        class Idx:
            def __index__(self):
                return 2

        class L(list):
            pass

        class Loud(list):
            def __getitem__(self, key):
                return "loud"

        xs = list(range(6))
        for _ in range(N):
            got = (xs[Idx() :], xs[: Idx()], L(xs)[1:3], Loud(xs)[1:3])
        self.assertEqual(got, ([2, 3, 4, 5], [0, 1], [1, 2], "loud"))


if __name__ == "__main__":
    unittest.main()
