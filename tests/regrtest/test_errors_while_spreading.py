"""What ``f(*x)``, ``f(**x)``, ``[*x]`` and ``{**x}`` say when x can't be
spread, and that an error raised on the way is the one that comes out; and
reading a function's attributes once they are deleted."""

import unittest

ROUNDS = 300


def f(*args, **kwargs):
    return args, kwargs


def late():
    yield 1
    raise TypeError("late")


class IterRaises:
    def __iter__(self):
        raise TypeError("from iter")


class IterAnswersInt:
    def __iter__(self):
        return 5


class ItemRaises:
    def __getitem__(self, i):
        raise TypeError("from getitem")


class NoIter:
    __iter__ = None


class Bare:
    pass


class KeysRaise:
    def keys(self):
        raise TypeError("from keys")


class ValueRaises:
    def keys(self):
        return ["k"]

    def __getitem__(self, k):
        raise TypeError("from value")


class KeysMissing:
    def keys(self):
        raise AttributeError("hidden")


class Spreading(unittest.TestCase):
    def check(self, call, make, text):
        for _ in range(ROUNDS):
            with self.assertRaises(TypeError) as cm:
                call(make())
            self.assertEqual(str(cm.exception), text)

    def test_raised_on_the_way(self):
        for make, text in (
            (late, "late"),
            (IterRaises, "from iter"),
            (ItemRaises, "from getitem"),
            (IterAnswersInt, "iter() returned non-iterator of type 'int'"),
        ):
            with self.subTest(make=make):
                for call in (
                    lambda x: f(*x),
                    lambda x: f(0, *x),
                    lambda x: f(*x, 2),
                    lambda x: f(*x, **{"a": 1}),
                    lambda x: [*x],
                    lambda x: (*x,),
                    lambda x: {*x},
                ):
                    self.check(call, make, text)

    def test_not_iterable(self):
        for make, name in ((Bare, "Bare"), (lambda: 5, "int")):
            with self.subTest(name=name):
                text = f"Value after * must be an iterable, not {name}"
                self.check(lambda x: [*x], make, text)
                self.check(lambda x: f(0, *x), make, text)
                text = f"'{name}' object is not iterable"
                self.check(lambda x: {*x}, make, text)
        for _ in range(ROUNDS):
            self.assertRaises(TypeError, lambda: [*NoIter()])

    def test_mappings_that_raise(self):
        for make, text in (
            (KeysRaise, "from keys"),
            (ValueRaises, "from value"),
        ):
            with self.subTest(make=make):
                self.check(lambda x: f(**x), make, text)
                self.check(lambda x: f(a=1, **x), make, text)
                self.check(lambda x: {**x}, make, text)

    def test_not_mappings(self):
        for make, name in ((Bare, "Bare"), (KeysMissing, "KeysMissing")):
            with self.subTest(name=name):
                self.check(
                    lambda x: {**x}, make, f"'{name}' object is not a mapping"
                )
                for _ in range(ROUNDS):
                    with self.assertRaisesRegex(
                        TypeError,
                        rf"argument after \*\* must be a mapping, not {name}",
                    ):
                        f(**make())


class Deleted(unittest.TestCase):
    def test_doc_and_module(self):
        for _ in range(ROUNDS):

            def g():
                "said"

            self.assertEqual(g.__doc__, "said")
            del g.__doc__
            self.assertIsNone(g.__doc__)
            del g.__doc__
            self.assertIsNone(g.__doc__)
            g.__doc__ = "again"
            self.assertEqual(g.__doc__, "again")
            del g.__module__
            self.assertIsNone(g.__module__)


if __name__ == "__main__":
    unittest.main()
