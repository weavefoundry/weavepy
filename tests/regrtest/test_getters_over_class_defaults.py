"""Reading a name off instances whose class also holds a plain value for it.

A dataclass field with a default, or a class-level default an
`__init__` overwrites, leaves a plain value on the class under the same
name the instance stores. `attrgetter`, `getattr`, `hasattr` and key
functions built on them read the instance's own value at the place its
class's instances keep the name, and the class's value only where an
instance has none. These tests pin which value each read gets, for
instances laid out differently, and across changes to the class.
"""

import dataclasses
import operator
import unittest

ROUNDS = 300


@dataclasses.dataclass
class Record:
    x: int
    y: int = 0
    name: str = "n"
    pair: tuple = ()
    nothing: object = None
    ratio: float = 1.5


class Config:
    y = 0
    label = "class"

    def describe(self):
        return "method"

    def __init__(self, y=None):
        if y is not None:
            self.y = y


class Derived(Config):
    pass


def reads(objs, name):
    get = operator.attrgetter(name)
    return (
        [get(o) for o in objs],
        list(map(get, objs)),
        [getattr(o, name) for o in objs],
        [getattr(o, name, "default") for o in objs],
        [hasattr(o, name) for o in objs],
        min(map(get, objs)),
    )


class InstanceOrClass(unittest.TestCase):
    def test_dataclass_fields_with_defaults(self):
        for _ in range(ROUNDS):
            rs = [Record(i, i % 3) for i in range(6)] + [Record(9)]
            xs, ys = [0, 1, 2, 3, 4, 5, 9], [0, 1, 2, 0, 1, 2, 0]
            self.assertEqual(reads(rs, "x"), (xs, xs, xs, xs, [True] * 7, 0))
            self.assertEqual(reads(rs, "y"), (ys, ys, ys, ys, [True] * 7, 0))
            names = ["n"] * 7
            self.assertEqual(reads(rs, "name"), (names, names, names, names, [True] * 7, "n"))
            self.assertEqual(sorted(rs, key=operator.attrgetter("y"))[0].x, 0)
            self.assertEqual(max(rs, key=operator.attrgetter("y")).x, 2)
            self.assertEqual([r.x for r in sorted(rs, key=operator.attrgetter("ratio", "x"))], xs)

    def test_instances_with_and_without_their_own_value(self):
        for _ in range(ROUNDS):
            cs = [Config(), Config(5), Derived(), Derived(7), Config()]
            ys = [0, 5, 0, 7, 0]
            self.assertEqual(reads(cs, "y"), (ys, ys, ys, ys, [True] * 5, 0))
            labels = ["class"] * 5
            self.assertEqual(reads(cs, "label")[:3], (labels, labels, labels))

    def test_an_instance_that_drops_its_value(self):
        get = operator.attrgetter("y")
        for _ in range(ROUNDS):
            r = Record(1, 2)
            self.assertEqual((get(r), getattr(r, "y")), (2, 2))
            del r.y
            self.assertEqual((get(r), getattr(r, "y"), hasattr(r, "y")), (0, 0, True))

    def test_a_method_one_instance_shadows(self):
        get = operator.attrgetter("describe")
        for _ in range(ROUNDS):
            a, b = Config(), Config()
            b.describe = "own"
            self.assertEqual(getattr(b, "describe"), "own")
            self.assertEqual(getattr(a, "describe")(), "method")
            self.assertEqual([type(v).__name__ for v in map(get, [a, b])], ["method", "str"])

    def test_instances_laid_out_differently(self):
        get = operator.attrgetter("y")
        for _ in range(ROUNDS):
            first = Config(1)
            late = Config.__new__(Config)
            late.other = 1
            late.y = 2
            through_dict = Config.__new__(Config)
            through_dict.__dict__["y"] = 3
            without = Config()
            objs = [first, late, through_dict, without, first]
            self.assertEqual(list(map(get, objs)), [1, 2, 3, 0, 1])
            self.assertEqual([getattr(o, "y") for o in objs], [1, 2, 3, 0, 1])
            self.assertIs(sorted(objs[:4], key=get)[0], without)


class ClassChanges(unittest.TestCase):
    def test_a_property_then_a_value_then_nothing(self):
        class Shifting:
            y = 0

            def __init__(self, y):
                self.y = y

        get = operator.attrgetter("y")
        cs = [Shifting(i) for i in range(1, 5)]
        for _ in range(ROUNDS):
            self.assertEqual(list(map(get, cs)), [1, 2, 3, 4])
            self.assertEqual([getattr(c, "y") for c in cs], [1, 2, 3, 4])
        # A property is a data descriptor: it wins over every instance.
        Shifting.y = property(lambda self: "prop")
        for _ in range(ROUNDS):
            self.assertEqual(list(map(get, cs)), ["prop"] * 4)
            self.assertEqual([getattr(c, "y") for c in cs], ["prop"] * 4)
        Shifting.y = 10
        bare = Shifting.__new__(Shifting)
        for _ in range(ROUNDS):
            self.assertEqual(list(map(get, cs + [bare])), [1, 2, 3, 4, 10])
        del Shifting.y
        for _ in range(ROUNDS):
            self.assertEqual(list(map(get, cs)), [1, 2, 3, 4])
            self.assertEqual((getattr(bare, "y", "default"), hasattr(bare, "y")), ("default", False))
            with self.assertRaises(AttributeError):
                get(bare)


if __name__ == "__main__":
    unittest.main()
