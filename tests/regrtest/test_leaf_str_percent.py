"""A `__str__` or `__repr__` that formats its fields with `%` (or repeats a
string with `*`) evaluates frameless: the text of every conversion, a
tuple of arguments, a field that is itself an instance (its `__str__`
runs), a bad conversion's TypeError, a missing argument, and a field
changed later match the general call, through `str()`, `"%s" % obj`,
`"{}".format(obj)`, `f"{obj}"` and `map(str, ...)`."""

import unittest


class Q:
    def __init__(self, n, name="q", x=1.5):
        self.n = n
        self.name = name
        self.x = x

    def __str__(self):
        return "Q%d" % self.n

    def __repr__(self):
        return "Q(%r, %s, %5.2f, %x)" % (self.name, self.n, self.x, self.n)


class Bar:
    def __init__(self, k):
        self.k = k

    def __str__(self):
        return "-" * self.k


class Outer:
    def __init__(self, inner):
        self.inner = inner

    def __str__(self):
        return "<%s>" % self.inner


class Bad:
    def __init__(self, v):
        self.v = v

    def __str__(self):
        return "%d" % self.v


class Short:
    def __str__(self):
        return "%s %s" % ("a",)


class LeafStrPercent(unittest.TestCase):
    def test_text(self):
        q = Q(26, "zz", 2.25)
        out = []
        for i in range(3000):
            out.append((str(q), repr(q), "%s" % q, "{}".format(q), f"{q}", str(Bar(i % 4))))
        self.assertEqual(out[5], ("Q26", "Q('zz', 26,  2.25, 1a)", "Q26", "Q26", "Q26", "-"))
        self.assertEqual(out[7][5], "---")
        self.assertEqual(", ".join(map(str, [Q(1), Q(2)])), "Q1, Q2")

    def test_nested_and_changed(self):
        o = Outer(Q(3))
        out = []
        for i in range(2000):
            out.append(str(o))
        o.inner = Outer(Q(4))
        for i in range(2000):
            out.append(str(o))
        self.assertEqual((out[0], out[-1]), ("<Q3>", "<<Q4>>"))
        q = Q(1)
        seen = []
        for i in range(2000):
            q.n = i
            seen.append(str(q))
        self.assertEqual(seen[-1], "Q1999")

    def test_errors(self):
        for i in range(1000):
            self.assertEqual(str(Bad(i)), str(i))
        for i in range(500):
            with self.assertRaises(TypeError) as cm:
                str(Bad("x"))
            with self.assertRaises(TypeError) as sm:
                str(Short())
        self.assertEqual(str(cm.exception), "%d format: a real number is required, not str")
        self.assertEqual(str(sm.exception), "not enough arguments for format string")


if __name__ == "__main__":
    unittest.main()
