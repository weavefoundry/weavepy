"""`operator.attrgetter` over enum members.

`attrgetter("name")` and `attrgetter("value")` of a member read the
field `enum.property` returns without calling its `__get__`. These tests
check the result against the general path's for plain, int, flag and
string enums, several names, dotted names, a class that overrides
`name` or `value`, members with extra attributes, and errors.
"""

import enum
import operator
import unittest

N = 3000


class Color(enum.Enum):
    RED = 1
    GREEN = "g"


class Num(enum.IntEnum):
    ONE = 1
    TWO = 2


class Perm(enum.Flag):
    R = 4
    W = 2


class Text(enum.StrEnum):
    A = "a"


class Planet(enum.Enum):
    EARTH = (5.97, 6.37)

    def __init__(self, mass, radius):
        self.mass = mass
        self.radius = radius


class Renamed(enum.Enum):
    X = 1

    @property
    def name(self):
        return "renamed"

    @enum.property
    def value(self):
        return ("v", self._value_)


name_of = operator.attrgetter("name")
value_of = operator.attrgetter("value")
both = operator.attrgetter("name", "value")


class AttrgetterEnumTests(unittest.TestCase):
    def test_name_and_value(self):
        members = [Color.RED, Color.GREEN, Num.TWO, Perm.R, Text.A, Planet.EARTH]
        for _ in range(N // len(members)):
            for m in members:
                self.assertIs(name_of(m), m._name_)
                self.assertIs(value_of(m), m._value_)
                self.assertEqual(both(m), (m._name_, m._value_))

    def test_sort_and_map(self):
        ms = [Num.TWO, Num.ONE]
        for _ in range(N // 2):
            self.assertEqual(sorted(ms, key=value_of), [Num.ONE, Num.TWO])
            self.assertEqual(list(map(name_of, ms)), ["TWO", "ONE"])

    def test_composite_flag(self):
        rw = Perm.R | Perm.W
        for _ in range(N):
            self.assertEqual(value_of(rw), 6)
        self.assertEqual(name_of(rw), rw.name)
        self.assertIsNone(name_of(Perm(0)))

    def test_overridden_properties(self):
        for _ in range(N):
            name_of(Color.RED)
        self.assertEqual(name_of(Renamed.X), "renamed")
        self.assertEqual(value_of(Renamed.X), ("v", 1))

    def test_other_attributes_and_dotted(self):
        mass = operator.attrgetter("mass", "radius")
        dotted = operator.attrgetter("value.real")
        for _ in range(N):
            self.assertEqual(mass(Planet.EARTH), (5.97, 6.37))
            self.assertEqual(dotted(Num.TWO), 2)
        self.assertEqual(operator.attrgetter("name.upper")(Color.RED)(), "RED")

    def test_missing(self):
        for _ in range(N):
            name_of(Color.RED)
        with self.assertRaises(AttributeError):
            operator.attrgetter("nope")(Color.RED)

    def test_class_attribute_changes(self):
        class E(enum.Enum):
            A = 1

        for _ in range(N):
            self.assertEqual(name_of(E.A), "A")
        type.__setattr__(E, "name", property(lambda self: "patched"))
        self.assertEqual(name_of(E.A), "patched")
        self.assertEqual(E.A.name, "patched")


if __name__ == "__main__":
    unittest.main()
