"""f(*lst) of a pure or effect leaf over a list, and f(*t) of a function
that takes only *args, in loops long enough for every tier."""

import gc
import unittest

N = 3000


def two(a, b):
    return a - b


def star(*args):
    return args


class Box:
    died = []

    def __init__(self, tag):
        self.tag = tag

    def __del__(self):
        Box.died.append(self.tag)


class SpreadListsAndStarArgs(unittest.TestCase):
    def test_list_into_fixed_parameters(self):
        lst = [5, 3]
        t = 0
        for i in range(N):
            lst[0] = i
            t += two(*lst)
        self.assertEqual(t, sum(range(N)) - 3 * N)

    def test_list_of_the_wrong_length_raises(self):
        for n in (1, 3, 9):
            lst = list(range(n))
            for _ in range(N // 30):
                with self.assertRaises(TypeError):
                    two(*lst)

    def test_effect_leaf_changes_the_list(self):
        seen = []

        def grow(a, b):
            seen.append(a)
            return b

        lst = [1, 2]
        for _ in range(N):
            self.assertEqual(grow(*lst), 2)
        self.assertEqual(len(seen), N)

        def clear(a, b):
            lst.clear()
            return a + b

        for i in range(N):
            lst[:] = [i, 1]
            self.assertEqual(clear(*lst), i + 1)
            self.assertEqual(lst, [])

    def test_list_items_released(self):
        def first(a, b):
            return a.tag

        Box.died = []
        for i in range(N):
            self.assertEqual(first(*[Box(2 * i), Box(2 * i + 1)]), 2 * i)
        gc.collect()
        self.assertEqual(sorted(Box.died), list(range(2 * N)))

    def test_bound_method_over_a_list(self):
        class K:
            def __init__(self):
                self.base = 10

            def add(self, a, b):
                return self.base + a + b

        k = K()
        lst = [1, 2]
        for _ in range(N):
            self.assertEqual(k.add(*lst), 13)

    def test_star_args_gets_the_tuple(self):
        t = (1, "x", None)
        for _ in range(N):
            r = star(*t)
            self.assertEqual(r, t)
            self.assertIs(type(r), tuple)
        self.assertEqual(star(*()), ())

    def test_star_args_with_a_tuple_subclass(self):
        class T(tuple):
            pass

        t = T((1, 2))
        for _ in range(N):
            r = star(*t)
            self.assertIs(type(r), tuple)
            self.assertEqual(r, (1, 2))

    def test_star_args_with_cells_and_defaults(self):
        def outer():
            hits = 0

            def inner(*args):
                nonlocal hits
                hits += len(args)
                return args[-1]

            return inner, lambda: hits

        inner, hits = outer()
        t = (1, 2, 3)
        for _ in range(N):
            self.assertEqual(inner(*t), 3)
        self.assertEqual(hits(), 3 * N)

    def test_star_args_released(self):
        Box.died = []

        def keep_first(*args):
            return args[0].tag

        for i in range(N):
            self.assertEqual(keep_first(*(Box(i),)), i)
        gc.collect()
        self.assertEqual(len(Box.died), N)

    def test_star_args_function_replaced(self):
        global star
        saved = star
        t = (1, 2)
        try:
            for _ in range(N):
                self.assertEqual(star(*t), (1, 2))
            star = lambda *a: len(a)
            self.assertEqual(star(*t), 2)
            star = lambda a, b: a + b
            self.assertEqual(star(*t), 3)
        finally:
            star = saved


if __name__ == "__main__":
    unittest.main()
