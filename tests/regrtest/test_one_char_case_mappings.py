"""str case mappings of one-character strings.

A one-character ASCII result is the shared one-character string; the
mapping, hashing and equality must stay CPython's.
"""

import operator
import string
import unittest


class OneCharCaseMappingsTest(unittest.TestCase):
    def test_values(self):
        self.assertEqual("a".upper(), "A")
        self.assertEqual("B".lower(), "b")
        self.assertEqual("x".capitalize(), "X")
        self.assertEqual("y".title(), "Y")
        self.assertEqual("Q".swapcase(), "q")
        self.assertEqual("q".swapcase(), "Q")
        self.assertEqual("1".upper(), "1")
        self.assertEqual(hash("a".upper()), hash("A"))
        self.assertEqual({"A": 1}["a".upper()], 1)

    def test_all_ascii(self):
        for c in string.printable:
            self.assertEqual(c.upper(), c.upper()[:])
            self.assertEqual(len(c.upper()), 1)
            self.assertEqual(c.upper(), chr(ord(c) - 32) if "a" <= c <= "z" else c)
            self.assertEqual(c.lower(), chr(ord(c) + 32) if "A" <= c <= "Z" else c)
            self.assertEqual(c.swapcase(), c.lower() if c.isupper() else c.upper())
            self.assertEqual(c.title(), c.upper())
            self.assertEqual(c.capitalize(), c.upper())

    def test_in_loops(self):
        mc = operator.methodcaller("upper")
        out = None
        for _ in range(3000):
            out = list(map(mc, ["a", "b", "Z", "?"]))
        self.assertEqual(out, ["A", "B", "Z", "?"])
        self.assertEqual("".join(c.lower() for c in "HeLLo"), "hello")

    def test_subclass(self):
        class S(str):
            pass

        r = S("a").upper()
        self.assertIs(type(r), str)
        self.assertEqual(r, "A")


if __name__ == "__main__":
    unittest.main()
