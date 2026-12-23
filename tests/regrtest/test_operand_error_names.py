"""The error for operands an operator doesn't support names the operator."""

import operator
import unittest


class Plain:
    pass


class Declines:
    def __pow__(self, other, mod=None):
        return NotImplemented

    def __rpow__(self, other, mod=None):
        return NotImplemented

    def __add__(self, other):
        return NotImplemented


def message(f, *args):
    try:
        f(*args)
    except TypeError as e:
        return str(e)
    return None


def power(a, b):
    return a ** b


def power_in_place(a, b):
    a **= b
    return a


def add(a, b):
    return a + b


def add_in_place(a, b):
    a += b
    return a


class OperandErrorNames(unittest.TestCase):
    def test_power(self):
        for a, b in (Plain(), 2), (2, Plain()), ([], 2), ("a", 1.5), (Declines(), 2), (2, Declines()):
            names = f"'{type(a).__name__}' and '{type(b).__name__}'"
            shown = f"unsupported operand type(s) for ** or pow(): {names}"
            in_place = f"unsupported operand type(s) for **=: {names}"
            for _ in range(60):
                self.assertEqual(message(power, a, b), shown)
                self.assertEqual(message(pow, a, b), shown)
                self.assertEqual(message(operator.pow, a, b), shown)
                self.assertEqual(message(power_in_place, a, b), in_place)

    def test_two_instances_of_one_class(self):
        for cls in Plain, Declines:
            names = f"'{cls.__name__}' and '{cls.__name__}'"
            for _ in range(300):
                self.assertEqual(
                    message(power, cls(), cls()),
                    f"unsupported operand type(s) for ** or pow(): {names}")
                self.assertEqual(
                    message(power_in_place, cls(), cls()),
                    f"unsupported operand type(s) for **=: {names}")

    def test_the_others_name_themselves(self):
        for a, b in (Plain(), 2), (Declines(), Declines()):
            names = f"'{type(a).__name__}' and '{type(b).__name__}'"
            for _ in range(60):
                self.assertEqual(
                    message(add, a, b), f"unsupported operand type(s) for +: {names}")
                self.assertEqual(
                    message(add_in_place, a, b), f"unsupported operand type(s) for +=: {names}")


if __name__ == "__main__":
    unittest.main()
