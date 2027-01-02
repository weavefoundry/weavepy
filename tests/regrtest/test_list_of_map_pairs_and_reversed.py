"""list() and tuple() in warm functions of map(f, xs, ys) and
starmap(f, pairs) with native callbacks, and of reversed(xs) over a
list: results, unequal lengths (the first source's extra item consumed
as CPython consumes it), shared and part-used iterators, strict maps,
callbacks that raise or decline, lists that shrink or grow, and items
whose release runs __del__."""

import itertools
import operator
import unittest

N = 400


class Noisy:
    deaths = 0

    def __init__(self, v):
        self.v = v

    def __del__(self):
        Noisy.deaths += 1


class MapPairTest(unittest.TestCase):
    def test_results(self):
        a, b = [1, 2, 3], [10, 20, 30]
        for _ in range(N):
            self.assertEqual(list(map(operator.add, a, b)), [11, 22, 33])
            self.assertEqual(tuple(map(max, a, [2, 1, 5])), (2, 2, 5))
            self.assertEqual(list(map(pow, [2, 3], [3, 2])), [8, 9])
            self.assertEqual(list(map(operator.add, "ab", "cd")), ["ac", "bd"])
            self.assertEqual(list(map(operator.add, [], b)), [])
            self.assertEqual(list(map(operator.mul, range(3), range(1, 4))), [0, 2, 6])

    def test_unequal_lengths_consume_like_cpython(self):
        for _ in range(N):
            it = iter([1, 2, 3, 4])
            self.assertEqual(list(map(operator.add, it, [10, 20])), [11, 22])
            self.assertEqual(next(it), 4)
            jt = iter([10, 20])
            self.assertEqual(list(map(operator.add, [1, 2, 3], jt)), [11, 22])
            self.assertEqual(list(jt), [])
            kt = iter([1, 2])
            self.assertEqual(list(map(operator.add, kt, [5, 6, 7])), [6, 8])
            self.assertEqual(list(kt), [])

    def test_exhausted_sources_see_no_appends(self):
        for _ in range(N // 4):
            xs = [1, 2]
            it = iter(xs)
            self.assertEqual(list(map(operator.add, it, [1, 1])), [2, 3])
            xs.append(3)
            self.assertEqual(list(it), [])

    def test_strict(self):
        for _ in range(N // 4):
            self.assertEqual(list(map(operator.add, [1], [2], strict=True)), [3])
            with self.assertRaises(ValueError):
                list(map(operator.add, [1, 2], [2], strict=True))

    def test_callback_raises_or_declines(self):
        for _ in range(N // 4):
            with self.assertRaises(TypeError):
                list(map(operator.add, [1, "a"], [2, 3]))
            self.assertEqual(list(map(operator.add, [1, 2 ** 70], [2, 3])), [3, 2 ** 70 + 3])
            self.assertEqual(list(map(operator.add, [[1], 2], [[2], 3])), [[1, 2], 5])
            with self.assertRaises(ZeroDivisionError):
                list(map(operator.truediv, [1, 1], [1, 0]))

    def test_partly_used_map(self):
        for _ in range(N // 4):
            m = map(operator.add, [1, 2, 3], [1, 1, 1])
            self.assertEqual(next(m), 2)
            self.assertEqual(list(m), [3, 4])
            self.assertEqual(list(m), [])

    def test_starmap(self):
        pairs = [(1, 2), (3, 4), (5, 6)]
        for _ in range(N):
            self.assertEqual(list(itertools.starmap(operator.add, pairs)), [3, 7, 11])
            self.assertEqual(tuple(itertools.starmap(pow, [(2, 5), (3, 2)])), (32, 9))
            self.assertEqual(list(itertools.starmap(max, [(1, 9, 3), (4, 2)])), [9, 4])
            sm = itertools.starmap(operator.add, pairs)
            self.assertEqual(next(sm), 3)
            self.assertEqual(list(sm), [7, 11])
        with self.assertRaises(TypeError):
            list(itertools.starmap(operator.add, [(1, 2), (1,)]))
        self.assertEqual(list(itertools.starmap(operator.add, [(1, 2), ([1], [2])])), [3, [1, 2]])


class ReversedListTest(unittest.TestCase):
    def test_results(self):
        xs = [1, 2, 3]
        for _ in range(N):
            self.assertEqual(list(reversed(xs)), [3, 2, 1])
            self.assertEqual(tuple(reversed(xs)), (3, 2, 1))
            self.assertEqual(list(reversed([])), [])
            self.assertEqual(list(reversed(["a", (1, 2), None])), [None, (1, 2), "a"])

    def test_part_used_and_shared(self):
        for _ in range(N // 4):
            r = reversed([1, 2, 3, 4])
            self.assertEqual(next(r), 4)
            self.assertEqual(list(r), [3, 2, 1])
            self.assertEqual(list(r), [])
            self.assertRaises(StopIteration, next, r)

    def test_mutated_list(self):
        for _ in range(N // 4):
            xs = [1, 2, 3, 4]
            r = reversed(xs)
            del xs[2:]
            self.assertEqual(list(r), [])
            ys = [1, 2, 3]
            r = reversed(ys)
            ys.append(9)
            self.assertEqual(list(r), [3, 2, 1])
            ys.append(10)
            self.assertEqual(list(r), [])

    def test_subclass_and_dunders(self):
        class L(list):
            pass

        class R(list):
            def __reversed__(self):
                return iter([0])

        for _ in range(N // 4):
            self.assertEqual(list(reversed(L([1, 2]))), [2, 1])
            self.assertEqual(list(reversed(R([1, 2]))), [0])

    def test_items_with_finalizers(self):
        for _ in range(N // 8):
            before = Noisy.deaths
            out = list(reversed([Noisy(1), Noisy(2)]))
            self.assertEqual([o.v for o in out], [2, 1])
            del out
            self.assertEqual(Noisy.deaths, before + 2)


if __name__ == "__main__":
    unittest.main()
