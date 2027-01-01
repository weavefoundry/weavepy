"""``==`` and ``!=`` that the left side leaves to the right side's method.

A built-in value or a plain object against an instance whose class defines
``__eq__``, plain or over a built-in type, and memoryviews against bytes.
"""

import unittest
from collections import namedtuple

ROUNDS = 400
MISSING = object()


class Any:
    def __init__(self, *values):
        self.values = values
        self.seen = []

    def __eq__(self, other):
        self.seen.append(other)
        return other in self.values

    __hash__ = None


class Leaf:
    def __init__(self, value):
        self.value = value

    def __eq__(self, other):
        return other == self.value

    __hash__ = None


class In(namedtuple("In", ("values",))):
    def __new__(cls, *values):
        return super().__new__(cls, values)

    def __eq__(self, other):
        return other in self.values

    __hash__ = None


class NotIn(namedtuple("NotIn", ("values",))):
    def __new__(cls, *values):
        return super().__new__(cls, values)

    def __eq__(self, other):
        return other is not MISSING and other not in self.values

    def __ne__(self, other):
        return not self == other

    __hash__ = None


class Declines:
    def __eq__(self, other):
        return NotImplemented

    __hash__ = None


def eq(a, b):
    return a == b


def ne(a, b):
    return a != b


def branch(a, b):
    if a == b:
        return "yes"
    return "no"


LEFT = ["x", 1, 1.5, None, b"x", (1,), [1], {1: 2}, {1}, frozenset(),
        MISSING, len, int, 2 ** 80, True, range(3), 1j]


class Deferred(unittest.TestCase):
    def check(self, left, right, want):
        for _ in range(ROUNDS // 8):
            self.assertIs(eq(left, right), want)
            self.assertIs(ne(left, right), not want)
            self.assertEqual(branch(left, right), "yes" if want else "no")
            self.assertIs(eq(right, left), want)

    def test_instances(self):
        for cls in (Any, Leaf):
            for i, left in enumerate(LEFT):
                self.check(left, cls(left), True)
                other = LEFT[i - 3]
                self.check(left, cls(other), False)

    def test_what_the_method_sees(self):
        cond = Any("x")
        for _ in range(ROUNDS):
            self.assertTrue("x" == cond)
            self.assertFalse(MISSING == cond)
            self.assertTrue(None != cond)
        self.assertEqual(len(cond.seen), 3 * ROUNDS)
        self.assertIs(cond.seen[1], MISSING)
        self.assertIsNone(cond.seen[-1])

    def test_over_a_tuple(self):
        def get(d, key, cond):
            return d.get(key, MISSING) == cond

        d = {"k": "y"}
        for _ in range(ROUNDS):
            self.assertIs(get(d, "k", In("x", "y")), True)
            self.assertIs(get(d, "z", In("x", "y")), False)
            self.assertIs(get(d, "k", NotIn("x", "y")), False)
            self.assertIs(get(d, "k", NotIn("x")), True)
            self.assertIs(get(d, "z", NotIn("x")), False)
            self.assertIs("k" != NotIn("k"), True)
            # (In's own != is tuple's, which doesn't ask its __eq__.)
            self.assertIs(ne("x", In("x")), True)
            self.assertIs(ne(In("x"), "x"), True)
            self.assertIs(ne(In("x"), In("x")), False)
            self.assertIs(eq(None, In(None)), True)

    def test_declined(self):
        d = Declines()
        for left in LEFT:
            self.check(left, d, False)

    def test_declined_over_a_value(self):
        class S(str):
            def __eq__(self, other):
                return NotImplemented
            __hash__ = None

        class T(tuple):
            def __eq__(self, other):
                return NotImplemented
            __hash__ = None

        class I(int):
            def __eq__(self, other):
                return NotImplemented
            __hash__ = None

        for _ in range(ROUNDS):
            self.assertTrue(eq("a", S("a")))
            self.assertTrue(eq(S("a"), "a"))
            self.assertFalse(eq("b", S("a")))
            self.assertTrue(eq((1, 2), T((1, 2))))
            self.assertFalse(eq("ab", T((1, 2))))
            self.assertTrue(eq(3, I(3)))
            self.assertTrue(eq(3.0, I(3)))
            self.assertFalse(eq("3", I(3)))

    def test_numbers_over_int(self):
        class I(int):
            def __eq__(self, other):
                return "own"
            __hash__ = None

        for _ in range(ROUNDS):
            self.assertEqual(eq(3, I(3)), "own")
            self.assertIs(eq(3.0, I(3)), True)
            self.assertIs(eq(4.0, I(3)), False)
            self.assertEqual(eq("3", I(3)), "own")

    def test_answers_that_are_no_bools(self):
        class Expr:
            def __eq__(self, other):
                return [other]
            __hash__ = None

        e = Expr()
        for i in range(ROUNDS):
            self.assertEqual(eq(i, e), [i])
            self.assertEqual(eq("a", e), ["a"])
            self.assertEqual(branch(None, e), "yes")

    def test_raises(self):
        class Bad:
            def __eq__(self, other):
                raise ValueError(other)
            __hash__ = None

        b = Bad()
        for i in range(ROUNDS):
            for left in (i, "s", None, MISSING):
                with self.assertRaises(ValueError) as caught:
                    eq(left, b)
                self.assertIs(caught.exception.args[0], left)

    def test_operands_released(self):
        gone = []

        class Dies:
            def __init__(self, value):
                self.value = value

            def __eq__(self, other):
                return other == self.value

            __hash__ = None

            def __del__(self):
                gone.append(1)

        def same(x):
            return x == Dies(x)

        for i in range(ROUNDS):
            self.assertIs(same(i), True)
            self.assertIs(same("s"), True)
            self.assertEqual(len(gone), 2 * i + 2)


class Views(unittest.TestCase):
    def test_slices_and_bytes(self):
        data = b"abcdefghij" * 3

        def same(buf, pos, want):
            return buf[pos:pos + len(want)] == want

        for buf in (memoryview(data), memoryview(bytearray(data))):
            for _ in range(ROUNDS):
                self.assertIs(same(buf, 2, b"cd"), True)
                self.assertIs(same(buf, 3, b"cd"), False)
                self.assertIs(same(buf, 29, b"ja"), False)
                self.assertIs(same(buf, 2, bytearray(b"cd")), True)
                self.assertIs(b"cd" == buf[2:4], True)
                self.assertIs(buf[2:4] != b"cd", False)
                self.assertIs(buf[2:4] == buf[12:14], True)
                self.assertIs(buf[2:4] == buf[3:5], False)

    def test_other_views(self):
        data = bytes(range(250, 256)) + b"ab"
        v = memoryview(data)
        for _ in range(ROUNDS):
            self.assertFalse(eq(v.cast("b"), data))
            self.assertFalse(eq(v.cast("c"), data))
            self.assertFalse(eq(v.cast("B", (2, 4)), data))
            self.assertTrue(eq(v[::2], data[::2]))
            self.assertTrue(eq(v[::-1], data[::-1]))
            self.assertFalse(eq(v, "ab"))
            self.assertFalse(eq(v, None))
            self.assertTrue(eq(v, v))

    def test_released(self):
        for _ in range(ROUNDS):
            v, w = memoryview(b"ab"), memoryview(b"ab")
            self.assertTrue(eq(v, w))
            v.release()
            self.assertFalse(eq(v, b"ab"))
            self.assertFalse(eq(v, w))
            self.assertFalse(eq(w, v))
            self.assertTrue(eq(v, v))


if __name__ == "__main__":
    unittest.main()
