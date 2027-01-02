"""Operators over subclasses of the built-in types, kept and overridden."""

import collections
import unittest

ROUNDS = 300


class Number(int):
    pass


class Real(float):
    pass


class Loud(int):
    def __add__(self, other):
        return "add"

    def __radd__(self, other):
        return "radd"

    def __neg__(self):
        return "neg"

    def __abs__(self):
        return "abs"

    def __invert__(self):
        return "invert"

    def __round__(self, n=None):
        return "round", n


class Row(list):
    pass


class Joined(list):
    def __iadd__(self, other):
        self.append(other)
        return self


class Added(list):
    def __add__(self, other):
        return "added"


def math_of(a, b):
    return a + b, b + a, a - b, a * b, a // b, a % b, a & b, a | b, a ^ b


def one_of(a):
    return -a, +a, abs(a), ~a, round(a), round(a, 1)


def extend(a, b):
    a += b
    return a


class SubclassTests(unittest.TestCase):
    def test_numbers(self):
        for _ in range(ROUNDS):
            got = math_of(Number(7), 3)
            self.assertEqual(got, (10, 10, 4, 21, 2, 1, 3, 7, 4))
            self.assertEqual({type(x) for x in got}, {int})
            got = math_of(Number(7), Number(3))
            self.assertEqual(got, (10, 10, 4, 21, 2, 1, 3, 7, 4))
            self.assertEqual({type(x) for x in got}, {int})
            got = one_of(Number(-7))
            self.assertEqual(got, (7, -7, 7, 6, -7, -7))
            self.assertEqual({type(x) for x in got}, {int})
            r = Real(-1.25)
            got = -r, +r, abs(r), round(r, 1), r + 1, 1 - r, r * 2
            self.assertEqual(got, (1.25, -1.25, 1.25, -1.2, -0.25, 2.25, -2.5))
            self.assertEqual({type(x) for x in got}, {float})
            self.assertIs(type(round(r)), int)

    def test_numbers_with_operators_of_their_own(self):
        for _ in range(ROUNDS):
            a = Loud(5)
            self.assertEqual(
                one_of(a),
                ("neg", 5, "abs", "invert", ("round", None), ("round", 1)))
            self.assertEqual(a + 1, "add")
            self.assertEqual(1 + a, "radd")
            self.assertEqual(Number(1) + a, 6)
            self.assertEqual(a - 1, 4)

    def test_lists_extended_in_place(self):
        for _ in range(ROUNDS):
            a = Row([1])
            for more in ([2], (3,), {4: 5}, "ab", range(2), Row([6]),
                         collections.deque([7]), iter([8])):
                self.assertIs(extend(a, more), a)
            self.assertEqual(a, [1, 2, 3, 4, "a", "b", 0, 1, 6, 7, 8])
            b = Row([1, 2])
            self.assertIs(extend(b, b), b)
            self.assertEqual(b, [1, 2, 1, 2])
            with self.assertRaises(TypeError):
                extend(b, 5)
            self.assertEqual(b, [1, 2, 1, 2])
            self.assertEqual(extend(Joined([1]), [2]), [1, [2]])
            c = Added([1])
            self.assertIs(extend(c, [2]), c)
            self.assertEqual(c, [1, 2])

    def test_a_list_class_that_changes(self):
        class Later(list):
            pass

        for i in range(ROUNDS):
            a = Later([1])
            if i == ROUNDS - 1:
                Later.__iadd__ = lambda self, other: "changed"
                self.assertEqual(extend(a, [2]), "changed")
            else:
                self.assertEqual(extend(a, [2]), [1, 2])

    def test_deques_and_ordered_dicts_against_other_kinds(self):
        def same(a, b):
            return a == b, b == a, a != b, b != a

        d = collections.deque([1])
        od = collections.OrderedDict(a=1)
        others = [None, 1, "x", (1,), [1], {1}, object(), len, range(1)]
        for _ in range(ROUNDS // 5):
            for x in others:
                self.assertEqual(same(d, x), (False, False, True, True))
                self.assertEqual(same(od, x), (False, False, True, True))
            self.assertEqual(same(d, od), (False, False, True, True))
            self.assertEqual(same(od, {"a": 1}), (True, True, False, False))
            self.assertEqual(same(od, od.copy()), (True, True, False, False))
            self.assertEqual(same(d, d.copy()), (True, True, False, False))
            self.assertIn(d.copy(), collections.deque([2, d]))
            self.assertNotIn([1], collections.deque([2, d]))

    def test_an_operand_that_answers_for_both(self):
        class Equal:
            def __eq__(self, other):
                return "eq"

            __hash__ = None

        for _ in range(ROUNDS):
            self.assertEqual(collections.deque() == Equal(), "eq")
            self.assertEqual(collections.OrderedDict() == Equal(), "eq")


if __name__ == "__main__":
    unittest.main()
