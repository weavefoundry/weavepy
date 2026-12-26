"""`sep.join(map(f, xs))` and `list(map(f, xs))` of a leaf builtin or of
`str` over a list, tuple or `bytes` cursor: results, the cursor left at
its end, effects made exactly once, and errors raised at the right item,
in loops long enough for every tier."""

import unittest

N = 3000


class Shown:
    calls = 0

    def __str__(self):
        Shown.calls += 1
        return "shown"


class Sized:
    def __len__(self):
        return 7


class JoinOfMap(unittest.TestCase):
    def test_str_of_scalars(self):
        xs = [1, -20, 2.5, True, None, "x", 10**30]
        want = ",".join([str(x) for x in xs])
        for _ in range(N):
            self.assertEqual(",".join(map(str, xs)), want)
            self.assertEqual("".join(map(str, (1, 2, 3))), "123")
            self.assertEqual("-".join(map(str, [])), "")

    def test_leaf_builtins(self):
        words = ["the", "Quick", "fox"]
        for _ in range(N):
            self.assertEqual(" ".join(map(str.upper, words)), "THE QUICK FOX")
            self.assertEqual("".join(map(chr, [97, 98, 99])), "abc")
            self.assertEqual("".join(map(chr, b"xyz")), "xyz")
            self.assertEqual("|".join(map(hex, (1, 255))), "0x1|0xff")

    def test_cursor_left_at_end(self):
        for _ in range(N):
            xs = [1, 2]
            it = iter(xs)
            self.assertEqual("".join(map(str, it)), "12")
            xs.append(3)
            self.assertEqual(list(it), [])
            it = iter(xs)
            next(it)
            self.assertEqual("".join(map(str, it)), "23")

    def test_python_str_called_once(self):
        Shown.calls = 0
        for _ in range(N):
            self.assertEqual("/".join(map(str, [1, Shown(), 2])), "1/shown/2")
        self.assertEqual(Shown.calls, N)

    def test_mutating_callback_runs_once(self):
        for _ in range(N):
            rows = [["a"], ["b"]]
            self.assertEqual("".join(map(list.pop, rows)), "ab")
            self.assertEqual(rows, [[], []])

    def test_errors(self):
        for _ in range(N):
            with self.assertRaises(TypeError):
                "".join(map(str.upper, ["a", 1]))
            with self.assertRaises(ValueError):
                "".join(map(chr, [97, -1]))
            with self.assertRaises(TypeError):
                "".join(map(len, ["ab"]))


class ListOfMap(unittest.TestCase):
    def test_results(self):
        words = "the quick brown fox".split()
        for _ in range(N):
            self.assertEqual(list(map(len, words)), [3, 5, 5, 3])
            self.assertEqual(tuple(map(abs, (-1, 2))), (1, 2))
            self.assertEqual(list(map(len, [])), [])
            self.assertEqual(list(map(len, ["ab", Sized()])), [2, 7])

    def test_cursor_left_at_end(self):
        for _ in range(N):
            xs = ["a", "bb"]
            it = iter(xs)
            self.assertEqual(list(map(len, it)), [1, 2])
            xs.append("ccc")
            self.assertEqual(list(it), [])

    def test_stop_iteration_ends_the_map(self):
        for _ in range(N):
            sources = [iter([1]), iter([]), iter([3])]
            self.assertEqual(list(map(next, sources)), [1])
            self.assertEqual(list(sources[2]), [3])

    def test_error_at_item(self):
        for _ in range(N):
            it = iter(["ab", 5, "c"])
            with self.assertRaises(TypeError):
                list(map(len, it))
            self.assertEqual(list(it), ["c"])

    def test_finalizer_of_last_item(self):
        log = []

        class Dying:
            def __len__(self):
                return 1

            def __del__(self):
                log.append("del")

        for _ in range(N // 10):
            log.clear()
            self.assertEqual(list(map(len, iter([Dying()]))), [1])
            self.assertEqual(log, ["del"])


if __name__ == "__main__":
    unittest.main()
