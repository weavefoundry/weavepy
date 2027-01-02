"""`str.lower()` and `str.upper()` of ASCII text already in that case.

An exact `str` may come back as itself; a subclass's instance must still
give a new exact `str`, and text that changes, or isn't ASCII, must map
as always.
"""

import unittest


class S(str):
    pass


class CaseTests(unittest.TestCase):
    def test_values(self):
        cases = ["", "abc", "ABC", "aBc", "hello world 123!", "ALL CAPS?", "x", "Z", "été", "ÉTÉ"]
        for _ in range(200):
            for s in cases:
                self.assertEqual(s.lower(), "".join(c.lower() for c in s))
                self.assertEqual(s.upper(), "".join(c.upper() for c in s))
                self.assertIs(type(s.lower()), str)
        self.assertEqual("straße".upper(), "STRASSE")
        self.assertEqual("İ".lower(), "i̇")
        self.assertEqual(sorted(["b", "A", "c"], key=str.lower), ["A", "b", "c"])

    def test_subclass(self):
        for s in ("abc", "ABC", "aBc", ""):
            t = S(s)
            for r in (t.lower(), t.upper(), str.lower(t), str.upper(t)):
                self.assertIs(type(r), str)
                self.assertIsNot(r, t)
            self.assertEqual(t.lower(), s.lower())
            self.assertEqual(t.upper(), s.upper())

    def test_other_cases_unchanged(self):
        self.assertEqual("hello".title(), "Hello")
        self.assertEqual("hello".capitalize(), "Hello")
        self.assertEqual("hello".swapcase(), "HELLO")
        self.assertEqual("123".swapcase(), "123")
        self.assertEqual("abc".casefold(), "abc")


if __name__ == "__main__":
    unittest.main()
