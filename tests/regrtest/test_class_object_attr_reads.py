"""Class attributes holding objects (a string, a class) read through
instances, in loops warm enough to compile: a local or global receiver,
an instance that later shadows the name, a class store, a site that sees
several classes, a value inherited from a base, and an enum
member's class attributes (Flag._get_value)."""

import enum
import unittest

N = 3000


class Plain:
    kind = int
    sep = ", "

    def __init__(self):
        self.v = 1

    def get_kind(self):
        return self.kind

    def get_sep(self):
        return self.sep


class HoldsTuple:
    kind = (1, 2)

    def get_kind(self):
        return self.kind


class Other:
    def kind(self):
        return "method"

    def get_kind(self):
        return self.kind


GLOBAL = Plain()


def read_local(o, n):
    out = None
    for _ in range(n):
        out = o.kind
    return out


def read_global(n):
    out = None
    for _ in range(n):
        out = GLOBAL.sep
    return out


def read_temp(n):
    out = None
    for _ in range(n):
        out = Plain().kind
    return out


def read_many(objs):
    return [o.kind for o in objs]


class ClassObjectAttrTests(unittest.TestCase):
    def test_local_and_global(self):
        self.assertIs(read_local(Plain(), N), int)
        self.assertEqual(read_global(N), ", ")
        self.assertIs(read_temp(N), int)

    def test_methods(self):
        p = Plain()
        for _ in range(N):
            self.assertIs(p.get_kind(), int)
            self.assertEqual(p.get_sep(), ", ")

    def test_instance_shadows_later(self):
        p = Plain()
        self.assertIs(read_local(p, N), int)
        p.kind = str
        self.assertIs(read_local(p, N), str)
        del p.kind
        self.assertIs(read_local(p, N), int)

    def test_class_store(self):
        class K:
            kind = int
        k = K()
        self.assertIs(read_local(k, N), int)
        K.kind = float
        self.assertIs(read_local(k, N), float)
        K.kind = "text"
        self.assertEqual(read_local(k, N), "text")
        del K.kind
        with self.assertRaises(AttributeError):
            read_local(k, 1)

    def test_class_subclass_value(self):
        class Base:
            kind = dict

        class Sub(Base):
            pass

        s = Sub()
        self.assertIs(read_local(s, N), dict)
        Base.kind = list
        self.assertIs(read_local(s, N), list)
        Sub.kind = set
        self.assertIs(read_local(s, N), set)

    def test_polymorphic_site(self):
        objs = [Plain(), Other(), HoldsTuple(), Plain()]
        for _ in range(N // 4):
            got = read_many(objs)
            self.assertIs(got[0], int)
            self.assertEqual(got[1](), "method")
            self.assertEqual(got[2], (1, 2))
            self.assertIs(got[3], int)

    def test_site_moves_to_new_class(self):
        classes = []
        for i in range(12):
            classes.append(type("K%d" % i, (), {"kind": "k%d" % i}))
        for i, cls in enumerate(classes):
            o = cls()
            self.assertEqual(read_local(o, 200), "k%d" % i)

    def test_published_dict(self):
        p = Plain()
        vars(p)
        p.__dict__["other"] = 2
        self.assertIs(read_local(p, N), int)
        p.__dict__["kind"] = bytes
        self.assertIs(read_local(p, N), bytes)


class Perm(enum.Flag):
    R = 4
    W = 2
    X = 1


class IPerm(enum.IntFlag):
    R = 4
    W = 2
    X = 1


class FlagTests(unittest.TestCase):
    def test_flag_ops(self):
        rw = Perm.R | Perm.W
        for _ in range(N):
            self.assertIs(Perm.R | Perm.W, rw)
            self.assertIn(Perm.R, rw)
            self.assertNotIn(Perm.X, rw)
            self.assertIs(rw & Perm.W, Perm.W)

    def test_intflag_with_int(self):
        for _ in range(N):
            v = IPerm.R | 2
            self.assertIs(type(v), IPerm)
            self.assertEqual(v, 6)
            self.assertEqual(IPerm.R & 6, 4)
            self.assertEqual(2 | IPerm.X, 3)

    def test_flag_rejects_int(self):
        for _ in range(100):
            with self.assertRaises(TypeError):
                Perm.R | 2

    def test_member_type(self):
        for _ in range(N):
            self.assertIs(IPerm.R._member_type_, int)
            self.assertIs(Perm.R._member_type_, object)


if __name__ == "__main__":
    unittest.main()
