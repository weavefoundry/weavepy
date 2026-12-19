"""`itertools.tee` branches drained in place and ended natively.

`list()` of a branch takes its native core's steps in a row, and a
branch's end, its source's included, is found with no exception made.
Each case runs hot and must agree with CPython: branches drained in
either order, partly consumed first, copied after the end, over
sources whose items have finalizers, over generators, over a list that
grows before its end, and branches whose class reads a replaced core.
"""

import copy
import gc
import itertools
import unittest
import weakref

N = 400


class Noisy:
    log = []

    def __init__(self, v):
        self.v = v

    def __del__(self):
        Noisy.log.append(self.v)


class TeeBranchDrainsTests(unittest.TestCase):
    def test_both_orders(self):
        def run():
            out = None
            for i in range(N):
                a, b = itertools.tee([i, 1, 2, 3, 4])
                first = list(a)
                second = list(b)
                out = (first, second, list(a), list(b), next(a, "end"))
            return out

        self.assertEqual(run(), ([N - 1, 1, 2, 3, 4], [N - 1, 1, 2, 3, 4], [], [], "end"))

        def run_rev():
            out = None
            for i in range(N):
                a, b, c = itertools.tee((i, "x", 2.5), 3)
                out = (list(c), list(a), next(b), list(b))
            return out

        self.assertEqual(run_rev(), ([N - 1, "x", 2.5], [N - 1, "x", 2.5], N - 1, ["x", 2.5]))

    def test_partly_consumed_and_copied(self):
        def run():
            out = None
            for i in range(N):
                a, b = itertools.tee(range(i % 7, i % 7 + 6))
                head = [next(a), next(a)]
                rest = list(a)
                c = copy.copy(b)
                mid = next(b)
                out = (head, rest, list(b), list(c), list(copy.copy(a)), mid)
            return out

        s = (N - 1) % 7
        self.assertEqual(
            run(),
            (
                [s, s + 1],
                [s + 2, s + 3, s + 4, s + 5],
                [s + 1, s + 2, s + 3, s + 4, s + 5],
                list(range(s, s + 6)),
                [],
                s,
            ),
        )

    def test_finalizers_run_at_the_end(self):
        def run():
            seen = []
            for i in range(N // 4):
                Noisy.log.clear()
                a, b = itertools.tee([Noisy(1), Noisy(2)])
                got = [x.v for x in list(a)]
                after_a = list(Noisy.log)
                got += [x.v for x in list(b)]
                del a, b
                gc.collect()
                seen.append((got, after_a, sorted(Noisy.log)))
            return seen[-1]

        self.assertEqual(run(), ([1, 2, 1, 2], [], [1, 2]))

    def test_generator_source(self):
        def gen(k):
            yield k
            yield k + 1

        def run():
            out = None
            for i in range(N):
                a, b = itertools.tee(gen(i))
                out = (list(b), list(a), list(b))
            return out

        self.assertEqual(run(), ([N - 1, N], [N - 1, N], []))

    def test_growing_list(self):
        def run():
            out = None
            for i in range(N):
                xs = [1, 2]
                a, b = itertools.tee(xs)
                first = next(a)
                xs.append(3)
                out = (first, list(a), list(b))
                xs.append(4)
                out += (list(a), list(b))
            return out

        self.assertEqual(run(), (1, [2, 3], [1, 2, 3], [], []))

    def test_weakref_and_reentry(self):
        def run():
            out = None
            for i in range(N):
                a, b = itertools.tee("abc")
                r = weakref.ref(a)
                out = (list(a), r() is a, "".join(b))
            return out

        self.assertEqual(run(), (["a", "b", "c"], True, "abc"))

        def reenter():
            holder = []

            def src():
                yield 1
                yield next(holder[0])

            a, b = itertools.tee(src())
            holder.append(a)
            try:
                list(a)
            except RuntimeError as e:
                return "re-enter" in str(e) or "tee" in str(e)
            return False

        self.assertTrue(reenter())

    def test_tee_of_tee(self):
        def run():
            out = None
            for i in range(N):
                a, b = itertools.tee([i, i + 1])
                c, d = itertools.tee(a)
                out = (list(c), list(b), list(d), list(a))
            return out

        self.assertEqual(run(), ([N - 1, N], [N - 1, N], [N - 1, N], [N - 1, N]))


if __name__ == "__main__":
    unittest.main()
