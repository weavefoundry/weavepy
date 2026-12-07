"""A class without `__slots__` of its own under one with members: the
members it inherits beside its instances' `__dict__`, read, stored and
deleted in warm code, unset, shadowed by the subclass, after `__class__`
assignment, copied and pickled; and `dict(zip(it, ...))` over an instance
iterator."""
import collections
import copy
import pickle
import unittest

ROUNDS = 2000


def warm(check, *args):
    """`check`'s answers over a warm loop, which must all agree."""
    seen = None
    for _ in range(ROUNDS):
        got = check(*args)
        if seen is None:
            seen = got
        else:
            assert got == seen, (got, seen)
    return seen


class Base:
    __slots__ = ("x", "y")

    def __init__(self, x):
        self.x = x

    def get(self):
        return self.x


class Plain(Base):
    def __init__(self, x, z):
        super().__init__(x)
        self.z = z


class Mid(Base):
    __slots__ = ("w",)


class Leaf(Mid):
    pass


class Shadow(Base):
    def __init__(self):
        Base.y.__set__(self, "member")

    @property
    def x(self):
        return "prop"


class WithInit(Base):
    def __init__(self, a, b):
        self.a = a
        self.b = b


class Other:
    __slots__ = ("x", "y")


class Reads(unittest.TestCase):
    def test_member_and_dict_reads(self):
        def go(o):
            return o.x, o.get(), o.z, getattr(o, "y", "unset"), vars(o)
        self.assertEqual(warm(go, Plain(1, 2)), (1, 1, 2, "unset", {"z": 2}))

    def test_stores_and_deletes(self):
        def go():
            o = Plain(1, 2)
            o.x += 5
            o.y = "set"
            o.q = 7
            got = [o.x, o.y, o.q, sorted(vars(o))]
            del o.y
            try:
                o.y
            except AttributeError as e:
                got.append(str(e))
            o.__dict__["x"] = "in dict"
            got.append(o.x)
            return got
        self.assertEqual(warm(go), [6, "set", 7, ["q", "z"],
                                    "'Plain' object has no attribute 'y'",
                                    6])

    def test_deeper_and_mixed_bases(self):
        def go():
            o = Leaf(3)
            o.w = 4
            o.extra = 5
            return o.x, o.w, o.extra, o.get()
        self.assertEqual(warm(go), (3, 4, 5, 3))

    def test_subclass_property_wins(self):
        def go():
            o = Shadow()
            return o.x, o.get(), o.y
        self.assertEqual(warm(go), ("prop", "prop", "member"))

    def test_init_storing_dict_attributes(self):
        def go(n):
            return [(o.a, o.b, getattr(o, "x", None))
                    for o in (WithInit(i, -i) for i in range(n))]
        self.assertEqual(warm(go, 3), [(0, 0, None), (1, -1, None),
                                       (2, -2, None)])

    def test_class_assignment(self):
        class P2(Base):
            pass
        def go():
            o = Plain(1, 2)
            o.y = 9
            o.__class__ = P2
            return type(o).__name__, o.x, o.y, o.z
        self.assertEqual(warm(go), ("P2", 1, 9, 2))

    def test_many_classes_at_one_site(self):
        objs = [Plain(1, 0), Leaf(2), WithInit(0, 0), Mid(4), Base(5)]
        objs[2].x = 3
        def go():
            return [o.x for o in objs]
        self.assertEqual(warm(go), [1, 2, 3, 4, 5])


class CopiesAndPickles(unittest.TestCase):
    def test_copy_and_pickle(self):
        o = Plain(1, 2)
        o.y = [3]
        for c in (copy.copy(o), copy.deepcopy(o),
                  pickle.loads(pickle.dumps(o))):
            with self.subTest(c):
                self.assertEqual((c.x, c.y, c.z), (1, [3], 2))
        self.assertIs(copy.copy(o).y, o.y)
        self.assertIsNot(copy.deepcopy(o).y, o.y)

    def test_unset_member_copied_unset(self):
        c = copy.copy(Plain(1, 2))
        self.assertFalse(hasattr(c, "y"))


class DictOfZip(unittest.TestCase):
    def test_instance_iterator_first(self):
        class It:
            def __init__(self, n):
                self.i, self.n = 0, n

            def __iter__(self):
                return self

            def __next__(self):
                if self.i >= self.n:
                    raise StopIteration
                self.i += 1
                return self.i
        d = collections.deque("abc")
        def go():
            return (dict(zip(iter(d), range(5))), dict(zip(It(2), "xyz")),
                    dict(zip("xyz", It(5))))
        self.assertEqual(warm(go), ({"a": 0, "b": 1, "c": 2},
                                    {1: "x", 2: "y"},
                                    {"x": 1, "y": 2, "z": 3}))

    def test_error_in_source_propagates(self):
        def gen():
            yield 1
            raise ValueError("boom")
        with self.assertRaisesRegex(ValueError, "boom"):
            dict(zip(gen(), "ab"))


if __name__ == "__main__":
    unittest.main()
