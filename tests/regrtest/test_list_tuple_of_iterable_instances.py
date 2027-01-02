"""`list(obj)` and `tuple(obj)` of instances whose `__iter__` returns a
builtin iterator collect what that iterator yields, in compiled code as
in the interpreter, with `__len__` consulted as CPython's length hint
consults it and an iterator stored on the instance drained in place."""

import unittest

N = 3000


class Pair:
    def __init__(self, a, b):
        self.items = (a, b)

    def __iter__(self):
        return iter(self.items)


class WithLen(Pair):
    def __len__(self):
        return 2


class BadLen(Pair):
    def __len__(self):
        return -1


class Shared:
    def __init__(self, n):
        self.it = iter(range(n))

    def __iter__(self):
        return self.it


class ListBacked:
    def __init__(self, xs):
        self.xs = xs

    def __iter__(self):
        return iter(self.xs)


class NotIter:
    def __iter__(self):
        return 5


class Gen:
    def __iter__(self):
        yield 1
        yield 2


class IterableInstanceCollectTests(unittest.TestCase):
    def test_list_and_tuple(self):
        p = Pair(1, "b")
        self.assertEqual([list(p) for _ in range(N)][-1], [1, "b"])
        self.assertEqual([tuple(p) for _ in range(N)][-1], (1, "b"))

    def test_fresh_results(self):
        p = Pair(1, 2)
        out = [list(p) for _ in range(N)]
        out[0].append(3)
        self.assertEqual(out[1], [1, 2])
        self.assertIsNot(out[1], out[2])

    def test_with_len(self):
        w = WithLen(3, 4)
        self.assertEqual([list(w) for _ in range(N)][-1], [3, 4])

    def test_bad_len_raises(self):
        b = BadLen(3, 4)
        for _ in range(N // 10):
            with self.assertRaises(ValueError):
                list(b)

    def test_shared_iterator_drains(self):
        s = Shared(5)
        self.assertEqual(list(s), [0, 1, 2, 3, 4])
        self.assertEqual(list(s), [])
        out = [list(Shared(3)) for _ in range(N)]
        self.assertEqual(out[-1], [0, 1, 2])

    def test_list_backed_sees_changes(self):
        xs = [1]
        lb = ListBacked(xs)
        out = []
        for i in range(N):
            if i == N // 2:
                xs.append(2)
            out.append(tuple(lb))
        self.assertEqual(out[N // 2 - 1], (1,))
        self.assertEqual(out[N // 2], (1, 2))

    def test_not_an_iterator(self):
        n = NotIter()
        for _ in range(N // 10):
            with self.assertRaises(TypeError):
                list(n)

    def test_generator_iter(self):
        g = Gen()
        self.assertEqual([list(g) for _ in range(N)][-1], [1, 2])

    def test_heap_items(self):
        p = Pair([1], {"k": 2})
        out = [list(p) for _ in range(N)]
        self.assertIs(out[-1][0], p.items[0])
        self.assertEqual(out[-1], [[1], {"k": 2}])


if __name__ == "__main__":
    unittest.main()
