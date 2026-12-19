"""`list`, `tuple`, `set` and `dict` of a `zip` over plain sequences and of
a generator: results, what the sources are left holding (the item a
shorter source's end drops, the finalizer it runs), errors raised at the
right item and with CPython's wording, in loops long enough for every
tier."""

import unittest

N = 3000


class ContainersOfZips(unittest.TestCase):
    def test_rows(self):
        a, b, c = [1, 2, 3], (4, 5, 6), [7, 8]
        for _ in range(N):
            self.assertEqual(list(zip(a, b)), [(1, 4), (2, 5), (3, 6)])
            self.assertEqual(tuple(zip(a, b, c)), ((1, 4, 7), (2, 5, 8)))
            self.assertEqual(list(zip(*[a, b])), [(1, 4), (2, 5), (3, 6)])
            self.assertEqual(list(zip([], b)), [])

    def test_end_drops_one_item(self):
        for _ in range(N):
            x, y = iter([1, 2, 3]), iter([4])
            self.assertEqual(list(zip(x, y)), [(1, 4)])
            self.assertEqual(next(x), 3)
            self.assertEqual(list(y), [])

    def test_dropped_item_finalized(self):
        log = []

        class D:
            def __init__(self, n):
                self.n = n

            def __del__(self):
                log.append(self.n)

        for _ in range(N // 10):
            log.clear()
            rows = list(zip(iter([D(1), D(2)]), iter([0])))
            self.assertEqual(log, [2])
            self.assertEqual(rows[0][0].n, 1)
            del rows
            self.assertEqual(log, [2, 1])


class ContainersOfGenerators(unittest.TestCase):
    def test_results(self):
        words = "the quick brown fox".split()
        for _ in range(N):
            self.assertEqual(list(w for w in words), words)
            self.assertEqual(tuple(len(w) for w in words), (3, 5, 5, 3))
            self.assertEqual(set(len(w) for w in words), {3, 5})
            self.assertEqual(frozenset(w[0] for w in words), frozenset("tqbf"))
            self.assertEqual(dict((w, len(w)) for w in words)["quick"], 5)
            self.assertEqual(list(enumerate(w for w in words))[1], (1, "quick"))

    def test_partly_consumed_and_finished(self):
        for _ in range(N):
            g = (i * i for i in range(5))
            next(g)
            self.assertEqual(list(g), [1, 4, 9, 16])
            self.assertEqual(list(g), [])
            self.assertEqual(tuple(g), ())

    def test_raise_mid_way(self):
        def gen():
            yield 1
            raise KeyError("k")

        for _ in range(N):
            g = gen()
            with self.assertRaises(KeyError):
                list(g)
            self.assertEqual(list(g), [])

    def test_coroutine_is_not_iterable(self):
        async def co():
            pass

        c = co()
        with self.assertRaisesRegex(TypeError, "'coroutine' object is not iterable"):
            list(c)
        c.close()

    def test_dict_keys(self):
        try:
            {}[[]] = 1
        except TypeError as e:
            want = str(e)
        for _ in range(N):
            d = dict((k, 0) for k in (1, "a", 2.5, None, True, b"x", (1, 2)))
            self.assertEqual(len(d), 6)
            self.assertEqual(d[1], 0)
            nan = float("nan")
            self.assertEqual(len(dict((k, 0) for k in (nan, nan))), 1)
            with self.assertRaises(TypeError) as cm:
                dict((k, 0) for k in ("a", []))
            self.assertEqual(str(cm.exception), want)


if __name__ == "__main__":
    unittest.main()
