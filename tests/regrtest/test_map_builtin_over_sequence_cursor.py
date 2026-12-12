"""`list(map(f, xs))` of a builtin over a list's, tuple's or range's cursor.

Each item steps off the cursor in place; an item the builtin's leaf half
declines takes the full call, which may run code that changes the list,
and the cursor must end, raise and resume as stepping it one by one does.
"""

import unittest


class Sized:
    def __init__(self, n, log=None, grow=None):
        self.n = n
        self.log = log
        self.grow = grow

    def __len__(self):
        if self.log is not None:
            self.log.append(self.n)
        if self.grow is not None:
            self.grow.append("more")
        return self.n


class MapCursorTests(unittest.TestCase):
    def test_plain(self):
        words = "the quick brown fox jumps over the lazy dog".split()
        for _ in range(300):
            self.assertEqual(list(map(len, words)), [3, 5, 5, 3, 5, 4, 3, 4, 3])
            self.assertEqual(list(map(abs, (-1, 2, -3))), [1, 2, 3])
            self.assertEqual(list(map(str.upper, ["a", "b"])), ["A", "B"])
            self.assertEqual(list(map(abs, range(-2, 2))), [2, 1, 0, 1])
            self.assertEqual(sorted(map(len, words)), [3, 3, 3, 3, 4, 4, 5, 5, 5])

    def test_declined_items_run_code(self):
        log = []
        xs = ["ab", Sized(7, log), "c", Sized(2, log)]
        self.assertEqual(list(map(len, xs)), [2, 7, 1, 2])
        self.assertEqual(log, [7, 2])

    def test_list_grows_during_the_drain(self):
        xs = ["a"]
        xs.append(Sized(3, grow=xs))
        out = []
        for n in map(len, xs):
            out.append(n)
            if len(out) > 5:
                break
        self.assertEqual(out[:3], [1, 3, 4])
        xs = ["a", Sized(3, grow=None), "bb"]
        self.assertEqual(list(map(len, xs)), [1, 3, 2])

    def test_raise_and_resume(self):
        it = iter(["ab", 5, "cde"])
        m = map(len, it)
        with self.assertRaises(TypeError):
            list(m)
        self.assertEqual(list(m), [3])
        self.assertEqual(list(m), [])
        self.assertEqual(list(it), [])

    def test_partly_consumed_cursor(self):
        xs = ["a", "bb", "ccc", "dddd"]
        it = iter(xs)
        next(it)
        self.assertEqual(list(map(len, it)), [2, 3, 4])
        self.assertEqual(list(it), [])
        m = map(len, iter(xs))
        self.assertEqual(next(m), 1)
        self.assertEqual(list(m), [2, 3, 4])

    def test_exhausted_list_stays_ended(self):
        xs = ["a"]
        it = iter(xs)
        self.assertEqual(list(map(len, it)), [1])
        xs.append("bb")
        self.assertEqual(list(map(len, it)), [])


if __name__ == "__main__":
    unittest.main()
