"""`a != b` in compiled code where the class defines `__eq__` but not
`__ne__` (`object.__ne__` inverts the method's answer): bool answers,
`NotImplemented` (the reflected method, then identity), a non-bool answer
(its truth inverted), a subclass operand whose own method goes first, a
class that later gains `__ne__`, and `total_ordering`'s `__gt__`, which
uses `!=`."""

import functools
import unittest

N = 2000


class E:
    __slots__ = ("v",)

    def __init__(self, v):
        self.v = v

    def __eq__(self, o):
        return isinstance(o, E) and self.v == o.v

    __hash__ = None


class NI:
    def __init__(self, v):
        self.v = v

    def __eq__(self, o):
        if not isinstance(o, NI):
            return NotImplemented
        return self.v == o.v


class Other:
    def __eq__(self, o):
        return "yes"


class Num:
    def __init__(self, v):
        self.v = v

    def __eq__(self, o):
        return self.v - o.v


class Sub(E):
    __slots__ = ()

    def __ne__(self, o):
        return "sub"


class Late:
    def __init__(self, v):
        self.v = v

    def __eq__(self, o):
        return self.v == o.v


@functools.total_ordering
class V:
    def __init__(self, v):
        self.v = v

    def __eq__(self, o):
        return self.v == o.v

    def __lt__(self, o):
        return self.v < o.v


def ne_loop(a, b, n):
    t = 0
    for _ in range(n):
        if a != b:
            t += 1
    return t


def ne_value(a, b):
    return a != b


class NeInvertsEqTests(unittest.TestCase):
    def test_bool_answers(self):
        self.assertEqual(ne_loop(E(1), E(2), N), N)
        self.assertEqual(ne_loop(E(1), E(1), N), 0)
        self.assertEqual(ne_loop(E(1), 5, N), N)

    def test_not_implemented(self):
        self.assertEqual(ne_loop(NI(1), NI(1), N), 0)
        # NotImplemented from both sides: identity decides.
        x = NI(1)
        self.assertEqual(ne_loop(x, 3, N), N)
        for _ in range(N // 10):
            self.assertIs(ne_value(x, x), False)
            # The reflected `Other.__eq__` answers through `__ne__`'s default.
            self.assertIs(ne_value(x, Other()), False)

    def test_non_bool_answer(self):
        for _ in range(N // 10):
            self.assertIs(ne_value(Num(3), Num(3)), True)
            self.assertIs(ne_value(Num(3), Num(1)), False)

    def test_subclass_goes_first(self):
        for _ in range(N // 10):
            self.assertEqual(ne_value(E(1), Sub(1)), "sub")
            self.assertIs(ne_value(Sub(1), E(1)), "sub")

    def test_class_gains_ne(self):
        a, b = Late(1), Late(1)
        self.assertEqual(ne_loop(a, b, N), 0)
        Late.__ne__ = lambda self, o: True
        try:
            self.assertEqual(ne_loop(a, b, N), N)
        finally:
            del Late.__ne__
        self.assertEqual(ne_loop(a, b, N), 0)

    def test_total_ordering(self):
        vs = [V(i % 7) for i in range(10)]
        for _ in range(N // 10):
            self.assertEqual(max(vs).v, 6)
            self.assertEqual(min(vs).v, 0)
            self.assertTrue(vs[1] > vs[0])
            self.assertFalse(vs[0] > vs[0])
            self.assertTrue(vs[1] >= vs[1])

    def test_raising_eq(self):
        class Bad:
            def __eq__(self, o):
                raise KeyError("eq")

        for _ in range(N // 100):
            with self.assertRaises(KeyError):
                ne_value(Bad(), Bad())


if __name__ == "__main__":
    unittest.main()
