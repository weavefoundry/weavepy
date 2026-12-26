"""`str.join` and `bytes.join` of native iterators and with an empty
separator, in hot loops.

The parts must come out as CPython joins them, a bad part must raise
the same TypeError, and the iterator must be left exhausted.
"""

import unittest


class S(str):
    pass


class StrJoinNativeIterators(unittest.TestCase):
    def test_reversed_and_iter(self):
        L = ["ab", "c", "", "déf"]
        for i in range(3000):
            self.assertEqual("".join(reversed("abcdef")), "fedcba")
            self.assertEqual("-".join(iter(L)), "ab-c--déf")
            self.assertEqual("".join(iter(L)), "abcdéf")
            self.assertEqual(", ".join(reversed(L)), "déf, , c, ab")
            self.assertEqual(b"".join(iter([b"x", b"yz"])), b"xyz")
            self.assertEqual("".join(iter(())), "")
            self.assertEqual("".join(reversed([S("q"), "r"])), "rq")
            it = iter(L)
            next(it)
            self.assertEqual("".join(it), "cdéf")
            self.assertEqual(list(it), [])

    def test_empty_separator(self):
        parts = [str(i) for i in range(10)]
        for _ in range(3000):
            self.assertEqual("".join(parts), "0123456789")
            self.assertEqual("".join(("é", "a", "€")), "éa€")

    def test_bad_part(self):
        for _ in range(500):
            with self.assertRaises(TypeError) as cm:
                "".join(iter(["a", 1]))
            self.assertIn("sequence item 1: expected str instance, int found",
                          str(cm.exception))
            with self.assertRaises(TypeError):
                b"".join(iter([b"a", "b"]))


if __name__ == "__main__":
    unittest.main()
