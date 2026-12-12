"""str predicates called from compiled pure leaves.

An ASCII receiver's isdigit(), isalpha(), isspace(), isascii(), isalnum(),
isdecimal(), isnumeric(), islower() and isupper() are answered over its
bytes; anything else takes the method.
"""

import unittest

PREDS = ("isdigit", "isalpha", "isspace", "isascii", "isalnum",
         "isdecimal", "isnumeric", "islower", "isupper")


def digit(s):
    return s.isdigit()


def alpha(s):
    return s.isalpha()


def space(s):
    return s.isspace()


def ascii_(s):
    return s.isascii()


def alnum(s):
    return s.isalnum()


def decimal(s):
    return s.isdecimal()


def numeric(s):
    return s.isnumeric()


def lower(s):
    return s.islower()


def upper(s):
    return s.isupper()


FUNCS = dict(zip(PREDS, (digit, alpha, space, ascii_, alnum, decimal,
                         numeric, lower, upper)))


def octet(s):
    if not (s.isascii() and s.isdigit()):
        return -1
    if len(s) > 3:
        return -2
    return int(s, 10)


SAMPLES = [chr(i) for i in range(128)] + [
    "", "abc", "ABC", "aBc", "abc1", "ABC1", "123", "12a", " \t\n",
    "\x1c\x1d\x1e\x1f", "\x1b", "a b", "1.5", "_", "Ab1 ", "x\x00",
    "\u00b2", "\u0663", "\u00e9", "\u00c9", "\u2028", "\u00a0", "a\u00e9",
    "\U0001d7d8", "\u2167", "\u00bd",
]


class LeafStrPredicatesTest(unittest.TestCase):
    def test_predicates(self):
        for name, f in FUNCS.items():
            for _ in range(3):
                got = list(map(f, SAMPLES * 20))
            want = [getattr(s, name)() for s in SAMPLES] * 20
            self.assertEqual(got, want, name)

    def test_octets(self):
        parts = ["192", "168", "1", "1", "0x1", "\u0661", "1234", ""]
        for _ in range(3000):
            got = list(map(octet, parts))
        self.assertEqual(got, [192, 168, 1, 1, -1, -1, -2, -1])

    def test_subclass_receiver(self):
        class S(str):
            def isdigit(self):
                return "sub"

        for _ in range(3000):
            got = list(map(digit, [S("1"), "1"]))
        self.assertEqual(got, ["sub", True])


if __name__ == "__main__":
    unittest.main()
