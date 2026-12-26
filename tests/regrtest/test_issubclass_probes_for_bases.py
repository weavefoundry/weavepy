"""issubclass() asks an object that isn't a class for its __bases__."""

import abc
import unittest


class Plain:
    pass


class Slotted:
    __slots__ = ("a",)


class Stored:
    def __init__(self, bases):
        self.__bases__ = bases


class ByProperty:
    asked = 0

    @property
    def __bases__(self):
        type(self).asked += 1
        return (int,)


class ByHook:
    asked = 0

    def __getattr__(self, name):
        if name == "__bases__":
            type(self).asked += 1
            return (int,)
        raise AttributeError(name)


class Raising:
    def __getattr__(self, name):
        raise ZeroDivisionError(name)


class Everywhere:
    def __getattribute__(self, name):
        if name == "__bases__":
            return (int,)
        return object.__getattribute__(self, name)


def probe(value, cls):
    try:
        return issubclass(value, cls)
    except TypeError as e:
        return str(e)


NOT_A_CLASS = "issubclass() arg 1 must be a class"


class IssubclassProbes(unittest.TestCase):
    def test_values_without_bases(self):
        values = [Plain(), Slotted(), 3, "s", None, [], len, probe, Stored(3), Stored([int])]
        for _ in range(300):
            for value in values:
                self.assertEqual(probe(value, int), NOT_A_CLASS)
                self.assertEqual(probe(value, (str, int)), NOT_A_CLASS)

    def test_values_with_bases(self):
        for value in (Stored((int,)), ByProperty(), ByHook(), Everywhere()):
            for _ in range(200):
                self.assertIs(probe(value, int), True)
                self.assertIs(probe(value, str), False)
                self.assertIs(probe(value, (str, int)), True)
        self.assertGreaterEqual(ByProperty.asked, 600)
        self.assertGreaterEqual(ByHook.asked, 600)

    def test_an_error_is_the_callers(self):
        value = Raising()
        for _ in range(200):
            with self.assertRaises(ZeroDivisionError):
                issubclass(value, int)

    def test_bases_given_later(self):
        class Late:
            pass

        value = Late()
        answers = []
        for i in range(400):
            answers.append(probe(value, int))
            if i == 100:
                value.__bases__ = (int,)
            elif i == 200:
                del value.__bases__
            elif i == 300:
                Late.__getattr__ = lambda self, name: (int,)
        self.assertEqual(answers[:101], [NOT_A_CLASS] * 101)
        self.assertEqual(answers[101:201], [True] * 100)
        self.assertEqual(answers[201:301], [NOT_A_CLASS] * 100)
        self.assertEqual(answers[301:], [True] * 99)

    def test_abstract_classes(self):
        class Base(abc.ABC):
            pass

        for _ in range(200):
            for value in (Plain(), 3, "s"):
                with self.assertRaises(TypeError):
                    issubclass(value, Base)

    def test_classes(self):
        class A(int):
            pass

        for _ in range(300):
            self.assertIs(probe(A, int), True)
            self.assertIs(probe(int, A), False)
            self.assertIs(probe(A, Plain), False)
            self.assertIsInstance(probe(A, 3), str)


if __name__ == "__main__":
    unittest.main()
