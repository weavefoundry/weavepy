"""Lanes found by the i101 sweep: a `zip` that ends at its first plain
source, alone or under `enumerate`."""

import gc
import unittest

N = 300


class ZipFirstEndTests(unittest.TestCase):
    def test_enumerate_zip_loops(self):
        a = [1, 2, 3, 4]
        b = "abcd"
        c = (5, 6, 7, 8)
        for _ in range(N):
            got = [(j, x, y) for j, (x, y) in enumerate(zip(a, b))]
            self.assertEqual(got, [(0, 1, "a"), (1, 2, "b"), (2, 3, "c"),
                                   (3, 4, "d")])
            got = [t for j, t in enumerate(zip(a, c))]
            self.assertEqual(got, list(zip(a, c)))
            got = []
            for x, y, z in zip(a, b, c):
                got.append(x + z)
            self.assertEqual(got, [6, 8, 10, 12])

    def test_uneven_sources(self):
        for _ in range(N):
            self.assertEqual(list(zip([1, 2], "abcd")), [(1, "a"), (2, "b")])
            self.assertEqual(list(zip([1, 2, 3, 4], "ab")),
                             [(1, "a"), (2, "b")])
            self.assertEqual(list(enumerate(zip((), [1]))), [])

    def test_first_source_consumed_once(self):
        for _ in range(N):
            a = iter([1, 2, 3])
            b = [10]
            self.assertEqual(list(zip(a, b)), [(1, 10)])
            # The second source ended after taking 2 from the first.
            self.assertEqual(list(a), [3])
            a = iter([1, 2])
            b = iter([10, 20, 30])
            self.assertEqual(list(zip(a, b)), [(1, 10), (2, 20)])
            self.assertEqual(list(b), [30])

    def test_shared_first_source_stays_exhausted(self):
        for _ in range(N):
            lst = [1, 2]
            it = iter(lst)
            z = zip(it, "xyz")
            self.assertEqual([p for j, p in enumerate(z)],
                             [(1, "x"), (2, "y")])
            lst.append(3)
            self.assertEqual(list(it), [])
            self.assertEqual(list(z), [])

    def test_shared_first_source_plain_loops(self):
        for _ in range(N):
            lst = [1, 2]
            it = iter(lst)
            got = []
            for x, y in zip(it, "xyz"):
                got.append((x, y))
            self.assertEqual(got, [(1, "x"), (2, "y")])
            lst.append(3)
            self.assertEqual(list(it), [])
            lst = [1, 2]
            it = iter(lst)
            got = []
            for p in zip(it, (7, 8, 9)):
                got.append(p)
            lst.append(3)
            self.assertEqual(got, [(1, 7), (2, 8)])
            self.assertEqual(list(it), [])
            lst = [1, 2]
            it = iter(lst)
            z = zip(it, [5, 6, 7])
            e = enumerate(z)
            for j, (x, y) in e:
                pass
            lst.append(3)
            self.assertEqual(list(it), [])
            self.assertEqual(list(e), [])

    def test_held_adapters_end(self):
        for _ in range(N):
            z = zip([1, 2], [3, 4])
            e = enumerate(z)
            got = [(j, x, y) for j, (x, y) in e]
            self.assertEqual(got, [(0, 1, 3), (1, 2, 4)])
            self.assertEqual(list(e), [])
            self.assertEqual(list(z), [])
            e2 = enumerate(zip([1], [2]), 5)
            self.assertEqual([(j, p) for j, p in e2], [(5, (1, 2))])

    def test_enumerate_over_adapters_and_generators(self):
        def gen(n):
            for i in range(n):
                yield i * i

        for _ in range(N):
            self.assertEqual(list(enumerate(gen(3))), [(0, 0), (1, 1), (2, 4)])
            self.assertEqual(list(enumerate(gen(2), 7)), [(7, 0), (8, 1)])
            self.assertEqual(list(enumerate(gen(2), start=-1)),
                             [(-1, 0), (0, 1)])
            self.assertEqual(list(enumerate(map(str, [1, 2]), 2 ** 70)),
                             [(2 ** 70, "1"), (2 ** 70 + 1, "2")])
            self.assertEqual(list(enumerate(filter(None, [0, 1, 2]))),
                             [(0, 1), (1, 2)])
            g = gen(3)
            e = enumerate(g)
            self.assertIs(iter(e), e)
            self.assertEqual(next(e), (0, 0))
            self.assertEqual(next(g), 1)
            self.assertEqual(list(e), [(1, 4)])
            self.assertEqual(type(enumerate(zip())).__name__, "enumerate")
        with self.assertRaises(TypeError):
            enumerate(map(str, [1]), "x")

        class E(enumerate):
            pass

        self.assertEqual(list(E(zip("ab", "cd"), 1)),
                         [(1, ("a", "c")), (2, ("b", "d"))])

    def test_zip_after_end(self):
        for _ in range(N):
            z = zip([1], [2])
            e = enumerate(z)
            self.assertEqual(next(e), (0, (1, 2)))
            with self.assertRaises(StopIteration):
                next(e)
            with self.assertRaises(StopIteration):
                next(e)
            self.assertEqual(list(z), [])

    def test_strict(self):
        for _ in range(N):
            self.assertEqual(list(zip([1], [2], strict=True)), [(1, 2)])
            with self.assertRaises(ValueError):
                list(zip([1], [2, 3], strict=True))
            with self.assertRaises(ValueError):
                for j, (x, y) in enumerate(zip([1, 2], [2], strict=True)):
                    pass

    def test_finalizers_at_end(self):
        freed = []

        class Item:
            def __init__(self, k):
                self.k = k

            def __del__(self):
                freed.append(self.k)

        for i in range(50):
            freed.clear()
            seen = []
            for j, (x, y) in enumerate(zip([Item(1), Item(2)], "ab")):
                seen.append((j, x.k, y))
            del x
            gc.collect()
            self.assertEqual(seen, [(0, 1, "a"), (1, 2, "b")])
            self.assertEqual(sorted(freed), [1, 2])

    def test_list_subclass_source(self):
        class L(list):
            pass

        for _ in range(N):
            got = [(j, x) for j, (x, y) in enumerate(zip(L([1, 2]), "ab"))]
            self.assertEqual(got, [(0, 1), (1, 2)])


if __name__ == "__main__":
    unittest.main()
