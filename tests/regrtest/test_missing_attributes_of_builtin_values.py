"""Attributes that built-in values lack, match over kinds, and text of them.

A read that fails for one kind of value again and again is remembered, so
what may change that answer, and what the error says, is checked here.
"""

import collections.abc
import datetime
import unittest

ROUNDS = 400


def has(x):
    return hasattr(x, "marker")


def read(x):
    return x.marker


def read_or(x):
    return getattr(x, "marker", "none")


def tried(x):
    try:
        return x.marker
    except AttributeError:
        return "caught"


def values():
    class Plain:
        pass

    class Slotted:
        __slots__ = ()

    return [1, 1.5, 2 ** 70, "a", b"a", None, True, (1,), [1], {1: 2}, {1},
            frozenset(), range(3), slice(1), 3j, len, [].append, {}.keys(),
            {}.items(), memoryview(b"ab"), bytearray(b"a"), iter([]),
            datetime.date(2020, 1, 1), datetime.timedelta(1),
            Plain(), Slotted(), type(Plain().__dict__),
            vars(Plain), ...]


class AttributeTests(unittest.TestCase):
    def test_misses(self):
        xs = values()
        for _ in range(ROUNDS // 4):
            for x in xs:
                self.assertFalse(has(x))
                self.assertEqual(read_or(x), "none")
                self.assertEqual(tried(x), "caught")

    def test_messages(self):
        for x in values():
            if isinstance(x, type):
                want = f"type object '{x.__name__}' has no attribute 'marker'"
            else:
                name = type(x).__name__
                module = type(x).__module__
                if module == "datetime":
                    name = f"{module}.{name}"
                want = f"'{name}' object has no attribute 'marker'"
            for _ in range(3):
                try:
                    read(x)
                except AttributeError as e:
                    if not isinstance(x, type(iter([]))):
                        self.assertEqual(str(e), want)
                    self.assertEqual(e.name, "marker")
                    self.assertIs(e.obj, x)
                else:
                    self.fail("no error")

    def test_a_class_that_gains_it(self):
        class Num(int):
            pass

        class Base:
            pass

        class Child(Base):
            pass

        for make in (lambda: Num(3)), Child:
            x = make()
            for _ in range(ROUNDS):
                self.assertEqual(tried(x), "caught")
                self.assertFalse(has(x))
            cls = type(x).__mro__[-2 if type(x) is Child else 0]
            cls.marker = "class"
            self.assertEqual(
                (has(x), read(x), read_or(x), tried(x)),
                (True, "class", "class", "class"))
            del cls.marker
            self.assertEqual(tried(x), "caught")
            cls.__getattr__ = lambda self, name: name + "!"
            self.assertEqual((has(x), tried(x)), (True, "marker!"))
            del cls.__getattr__
            self.assertEqual((has(x), tried(x)), (False, "caught"))
            x.marker = "own"
            self.assertEqual((has(x), tried(x)), (True, "own"))


def shape(x):
    match x:
        case []:
            return "empty"
        case [first, *rest]:
            return "sequence", first, len(rest)
        case {"k": v}:
            return "mapping", v
        case {}:
            return "other mapping"
        case int():
            return "int"
    return "nothing"


class MatchTests(unittest.TestCase):
    def test_kinds(self):
        for _ in range(ROUNDS):
            self.assertEqual(shape([]), "empty")
            self.assertEqual(shape((1, 2)), ("sequence", 1, 1))
            self.assertEqual(shape(range(3)), ("sequence", 0, 2))
            self.assertEqual(shape(collections.deque("ab")),
                             ("sequence", "a", 1))
            self.assertEqual(shape({"k": 1}), ("mapping", 1))
            self.assertEqual(shape(collections.OrderedDict()), "other mapping")
            for x in "ab", b"ab", bytearray(b"ab"), {1}, iter([1]), None:
                self.assertEqual(shape(x), "nothing")
            self.assertEqual(shape(True), "int")

    def test_classes_registered_late(self):
        class Seq:
            def __len__(self):
                return 2

            def __getitem__(self, i):
                return (5, 6)[i]

        class Map:
            def __len__(self):
                return 1

            def keys(self):
                return ["k"]

            def get(self, key, default=None):
                return 7 if key == "k" else default

        for _ in range(ROUNDS):
            self.assertEqual(shape(Seq()), "nothing")
            self.assertEqual(shape(Map()), "nothing")
        collections.abc.Sequence.register(Seq)
        collections.abc.Mapping.register(Map)
        for _ in range(ROUNDS):
            self.assertEqual(shape(Seq()), ("sequence", 5, 1))
            self.assertEqual(shape(Map()), ("mapping", 7))


class TextTests(unittest.TestCase):
    def test_formatted(self):
        class Word(str):
            pass

        class Shown(str):
            def __str__(self):
                return "shown"

            def __format__(self, spec):
                return f"<{spec}>"

        def text(x):
            return f"{x}", f"{x!r}", f"{x!s}", f"[{x}]"

        for _ in range(ROUNDS):
            self.assertEqual(text(Word("a")), ("a", "'a'", "a", "[a]"))
            self.assertEqual(text(Shown("a")), ("<>", "'a'", "shown", "[<>]"))
            self.assertEqual(text(range(2)),
                             ("range(0, 2)",) * 3 + ("[range(0, 2)]",))
            self.assertEqual(text({1: (2,)}),
                             ("{1: (2,)}",) * 3 + ("[{1: (2,)}]",))


class ArgumentTests(unittest.TestCase):
    def test_assigned_defaults(self):
        def f(a, b, c=1):
            return a, b, c

        for _ in range(ROUNDS):
            with self.assertRaisesRegex(
                    TypeError, r"f\(\) takes from 2 to 3 positional "
                    r"arguments but 4 were given"):
                f(1, 2, 3, 4)
        f.__defaults__ = (8, 9)
        for _ in range(ROUNDS):
            self.assertEqual(f(1), (1, 8, 9))
            with self.assertRaisesRegex(
                    TypeError, r"f\(\) takes from 1 to 3 positional "
                    r"arguments but 4 were given"):
                f(1, 2, 3, 4)
        f.__defaults__ = None
        for _ in range(ROUNDS):
            with self.assertRaisesRegex(
                    TypeError, r"f\(\) takes 3 positional arguments but 4"):
                f(1, 2, 3, 4)
            with self.assertRaisesRegex(TypeError, "missing 1 required"):
                f(1, 2)


if __name__ == "__main__":
    unittest.main()
