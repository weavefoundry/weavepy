"""A `__str__`, `__repr__` or small function whose f-string formats strings,
ints, floats, bools and `None` evaluates frameless: the text of each kind
(float reprs too), many pieces, a piece that is an instance (its `__str__`
runs) or a `str` subclass, a string reused after another f-string extends
it, and fields changed later match the general call, through `str()`,
`repr()`, `"%s" % obj`, `"{}".format(obj)` and `map(str, ...)`."""

import unittest


class P:
    def __init__(self, x, y, label="p", flag=True, extra=None):
        self.x, self.y, self.label, self.flag, self.extra = x, y, label, flag, extra

    def __str__(self):
        return f"P({self.x}, {self.y})"

    def __repr__(self):
        return f"P(x={self.x}, y={self.y}, label={self.label}, flag={self.flag}, extra={self.extra})"


class Inner:
    def __str__(self):
        return "inner"


class MyStr(str):
    def __str__(self):
        return "mystr"


def pair(a, b):
    s = f"{a}"
    t = f"{s}-{b}"
    return (s, t)


def single(a):
    return f"{a}"


def wide(a, b, c):
    return f"{a}.{b}.{c}.{a}.{b}.{c}.{a}.{b}.{c}"


def wider(a, b, c):
    return f"{a}.{b}.{c}.{a}.{b}.{c}.{a}.{b}.{c}.{a}"


class LeafFString(unittest.TestCase):
    def test_text(self):
        p = P(3, 2.5, "lbl", False, None)
        out = []
        for i in range(3000):
            out.append((str(p), repr(p), "%s" % p, "{}".format(p), str(P(i, -i))))
        self.assertEqual(out[4][:4], ("P(3, 2.5)", "P(x=3, y=2.5, label=lbl, flag=False, extra=None)",
                                      "P(3, 2.5)", "P(3, 2.5)"))
        self.assertEqual(out[9][4], "P(9, -9)")
        self.assertEqual(", ".join(map(str, [P(1, 2), P(0.1, 1e20)])), "P(1, 2), P(0.1, 1e+20)")
        nan = float("nan")
        self.assertEqual(str(P(nan, float("-inf"))), "P(nan, -inf)")

    def test_pieces_that_decline(self):
        out = []
        for i in range(2000):
            out.append((str(P(Inner(), MyStr("m"))), str(P(i, (1, 2)))))
        self.assertEqual(out[0], ("P(inner, mystr)", "P(0, (1, 2))"))

    def test_reuse_and_changes(self):
        out = []
        for i in range(3000):
            out.append(pair(i, "z"))
            out.append(single("abc"))
        self.assertEqual(out[10], ("5", "5-z"))
        self.assertEqual(out[11], "abc")
        joined = [(wide(i, "b", 2.5), wider(i, None, True)) for i in range(2000)]
        self.assertEqual(joined[7], ("7.b.2.5.7.b.2.5.7.b.2.5", "7.None.True.7.None.True.7.None.True.7"))
        p = P(0, 0)
        seen = []
        for i in range(2000):
            p.x = i
            seen.append(str(p))
        p.y = "why"
        seen.append(str(p))
        self.assertEqual(seen[-2:], ["P(1999, 0)", "P(1999, why)"])


if __name__ == "__main__":
    unittest.main()
