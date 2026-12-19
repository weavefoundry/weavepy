"""`any` and `all` over `map` and `filter` adapters that step natively:
the answer and how far the source was consumed match the general loop
when an item decides early, at the end, when the callback's result needs
the full truth test (`__bool__`, `__len__`), when the callback raises,
and when a shared iterator is consumed by both; also `str.split` with a
one-byte separator into any number of fields, and `str.isupper` /
`str.islower` on ASCII and other text."""

import unittest

N = 2000


class Truthy:
    def __init__(self, v):
        self.v = v

    def __bool__(self):
        return self.v


class Sized:
    def __init__(self, n):
        self.n = n

    def __len__(self):
        return self.n


class AnyAllMapNativeTests(unittest.TestCase):
    def test_answers(self):
        words = "the quick Brown fox".split()
        for _ in range(N):
            self.assertTrue(any(map(str.istitle, words)))
            self.assertFalse(any(map(str.isupper, words)))
            self.assertFalse(all(map(str.islower, words)))
            self.assertTrue(all(map(str.isalpha, words)))
            self.assertFalse(any(map(str.isupper, [])))
            self.assertTrue(all(map(str.isupper, ())))

    def test_consumption_stops_at_decider(self):
        for _ in range(N // 10):
            it = iter(["a", "B", "c", "D"])
            self.assertTrue(any(map(str.isupper, it)))
            self.assertEqual(next(it), "c")
            it = iter(["a", "b", "C", "d"])
            self.assertFalse(all(map(str.islower, it)))
            self.assertEqual(list(it), ["d"])

    def test_shared_map(self):
        m = map(str.isupper, ["a", "B", "c", "D", "e"])
        self.assertTrue(any(m))
        self.assertEqual(list(m), [False, True, False])

    def test_full_truth_results(self):
        for _ in range(N // 10):
            self.assertTrue(any(map(Truthy, [False, False, True])))
            self.assertFalse(all(map(Truthy, [True, False])))
            self.assertTrue(any(map(Sized, [0, 0, 3])))
            self.assertFalse(any(map(Sized, [0, 0])))
            self.assertTrue(any(map(len, ["", "", "x"])))
            self.assertTrue(any(map(abs, [0, -2])))
            self.assertFalse(any(map(float, ["0", "0.0"])))
            self.assertTrue(any(map(tuple, [[], [1]])))

    def test_raises(self):
        with self.assertRaises(TypeError):
            any(map(str.isupper, ["a", 1]))
        with self.assertRaises(ValueError):
            any(map(int, ["0", "x"]))
        it = iter(["a", 1, "B"])
        with self.assertRaises(TypeError):
            any(map(str.isupper, it))
        self.assertEqual(list(it), ["B"])

    def test_filter_sources(self):
        for _ in range(N // 10):
            self.assertTrue(any(filter(None, [0, 0, 5])))
            self.assertFalse(any(filter(None, [0, "", None])))
            self.assertTrue(all(filter(None, [0, 1, 2])))

    def test_case_predicates(self):
        cases = ["", "ABC", "AbC", "abc", "A1!", "1!", "a1", "ÀB", "àb", "ǅ", "Σς", "ABÇ"]
        for _ in range(N // 10):
            self.assertEqual(
                [s.isupper() for s in cases],
                [False, True, False, False, True, False, False, True, False, False, False, True],
            )
            self.assertEqual(
                [s.islower() for s in cases],
                [False, False, False, True, False, False, True, False, True, False, False, False],
            )
        with self.assertRaises(TypeError) as cm:
            "a".isupper(1)
        self.assertEqual(str(cm.exception), "str.isupper() takes no arguments (1 given)")

    def test_split_one_byte(self):
        for _ in range(N):
            self.assertEqual("a,b,c".split(","), ["a", "b", "c"])
            self.assertEqual("".split(","), [""])
            self.assertEqual(",".split(","), ["", ""])
            self.assertEqual("a,b,c,d,e,f,g".split(","), list("abcdefg"))
            self.assertEqual("a,b,c,d".split(",", 2), ["a", "b", "c,d"])
            self.assertEqual("a, b, c".split(", "), ["a", "b", "c"])
            self.assertEqual("é,ü".split(","), ["é", "ü"])


if __name__ == "__main__":
    unittest.main()
