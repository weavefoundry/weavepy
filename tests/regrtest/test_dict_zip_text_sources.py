"""`dict(zip(text, values))` and `dict(zip(keys, text))` with a string
source keep CPython's pairs and leave the shared iterators where CPython's
zip leaves them: the longer source one item past the shorter's end,
non-ASCII characters, repeated keys, empty and unequal sources."""

import unittest

N = 3000


class DictZipTextTests(unittest.TestCase):
    def test_pairs(self):
        L = list(range(10))
        for _ in range(N):
            self.assertEqual(dict(zip("abc", L)), {"a": 0, "b": 1, "c": 2})
            self.assertEqual(dict(zip(L, "abc")), {0: "a", 1: "b", 2: "c"})
            self.assertEqual(dict(zip("abc", "xyz")), {"a": "x", "b": "y", "c": "z"})
            self.assertEqual(dict(zip("h\xe9€\U0001f600", (1, 2, 3, 4))),
                             {"h": 1, "\xe9": 2, "€": 3, "\U0001f600": 4})
            self.assertEqual(dict(zip("abab", L)), {"a": 2, "b": 3})
            self.assertEqual(dict(zip("", L)), {})
            self.assertEqual(dict(zip("abc", [])), {})
            self.assertEqual(list(dict(zip("cba", L))), ["c", "b", "a"])

    def test_iterators_left_in_place(self):
        for _ in range(N):
            # (The first source longer: its next item is taken and dropped
            # when the second has none.)
            k, v = iter("h\xe9€xyz"), iter([1, 2])
            self.assertEqual(dict(zip(k, v)), {"h": 1, "\xe9": 2})
            self.assertEqual(list(k), ["x", "y", "z"])
            self.assertEqual(list(v), [])
            # (The first source shorter: the second is left after the
            # pairs.)
            k, v = iter("ab"), iter("€xyz")
            self.assertEqual(dict(zip(k, v)), {"a": "€", "b": "x"})
            self.assertEqual(list(k), [])
            self.assertEqual(list(v), ["y", "z"])
            k = iter("abcdef")
            next(k)
            self.assertEqual(dict(zip(k, (1, 2, 3))), {"b": 1, "c": 2, "d": 3})
            self.assertEqual(list(k), ["f"])
            k, v = iter("abc"), iter("xyz")
            self.assertEqual(dict(zip(k, v)), {"a": "x", "b": "y", "c": "z"})
            self.assertEqual((list(k), list(v)), ([], []))

    def test_long_text(self):
        text = "".join(chr(0x61 + i % 26) for i in range(5000))
        values = list(range(4000))
        for _ in range(N // 100):
            d = dict(zip(text, values))
            self.assertEqual(len(d), 26)
            self.assertEqual(d["a"], 3978)
            self.assertEqual(dict(zip(values[:3], text)), {0: "a", 1: "b", 2: "c"})


if __name__ == "__main__":
    unittest.main()
