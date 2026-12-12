"""Enum.__members__, iteration over enum classes and mappingproxy loops.

Compiled code reads an enum class's __members__ as a read-only view of its
member map and iterates it, and remembers the tables iteration finds per
class version; each must see later changes as CPython does.
"""

import enum
import types
import unittest

N = 3000


class Col(enum.Enum):
    R = 1
    G = 2
    B = 3


class Sub(enum.EnumType):
    @property
    def __members__(cls):
        return {"own": 1}


class Other(enum.Enum, metaclass=Sub):
    X = 1


class Rev(enum.EnumType):
    def __iter__(cls):
        return reversed(list(super().__iter__()))


class Back(enum.Enum, metaclass=Rev):
    A = 1
    B = 2


def get_members(cls, name):
    out = None
    for _ in range(N):
        out = cls.__members__[name]
    return out


def iter_members(cls):
    out = []
    for _ in range(N):
        out = [k for k in cls.__members__]
    return out


def iter_class(cls):
    out = []
    for _ in range(N):
        out = [m.name for m in cls]
    return out


class EnumMembersViewTest(unittest.TestCase):
    def test_members_read(self):
        self.assertIs(get_members(Col, "G"), Col.G)
        self.assertEqual(iter_members(Col), ["R", "G", "B"])
        m = Col.__members__
        self.assertIs(type(m), types.MappingProxyType)
        with self.assertRaises(TypeError):
            m["Z"] = 1

    def test_overridden_members(self):
        self.assertEqual(get_members(Other, "own"), 1)
        self.assertEqual(iter_members(Other), ["own"])

    def test_overridden_iter(self):
        self.assertEqual(iter_class(Back), ["B", "A"])
        self.assertEqual(iter_class(Col), ["R", "G", "B"])

    def test_member_added_later(self):
        class E(enum.Enum):
            A = 1

        self.assertEqual(iter_class(E), ["A"])
        self.assertEqual(iter_members(E), ["A"])
        E._add_member_("B", E._new_member_(E))
        E.B._name_ = "B"
        E.B._value_ = 2
        E._member_names_.append("B")
        self.assertEqual(iter_class(E), ["A", "B"])
        self.assertEqual(iter_members(E), ["A", "B"])
        self.assertIs(get_members(E, "B"), E.B)

    def test_names_replaced(self):
        class E(enum.Enum):
            A = 1
            B = 2

        self.assertEqual(iter_class(E), ["A", "B"])
        type.__setattr__(E, "_member_names_", ["B"])
        self.assertEqual(iter_class(E), ["B"])
        type.__setattr__(E, "_member_map_", {"only": E.A})
        self.assertEqual(iter_members(E), ["only"])
        self.assertIs(get_members(E, "only"), E.A)

    def test_proxy_loop(self):
        d = {"a": 1, "b": 2}
        p = types.MappingProxyType(d)
        out = []
        for _ in range(N):
            out = [k for k in p]
        self.assertEqual(out, ["a", "b"])
        d["c"] = 3
        self.assertEqual([k for k in p], ["a", "b", "c"])
        with self.assertRaises(RuntimeError):
            for k in p:
                d[k + k] = 0

    def test_proxy_constructor(self):
        d = {"a": 1}
        out = None
        for _ in range(N):
            out = types.MappingProxyType(d)
        self.assertEqual(out["a"], 1)
        d["a"] = 2
        self.assertEqual(out["a"], 2)
        self.assertEqual(dict(types.MappingProxyType(out)), {"a": 2})
        with self.assertRaises(TypeError):
            types.MappingProxyType([1])
        with self.assertRaises(TypeError):
            types.MappingProxyType()


if __name__ == "__main__":
    unittest.main()
