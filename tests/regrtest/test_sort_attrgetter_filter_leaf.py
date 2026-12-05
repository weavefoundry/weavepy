"""`sorted` with an `attrgetter` key over `__slots__` instances, plain
instances, mixed classes, a missing slot and a dotted name; `filter` with
a leaf builtin predicate (its result's full truth test, a raise, a shared
iterator); and the ASCII paths of `str.isalpha`, `isalnum`, `isspace`,
`isdigit`, `isdecimal` and `isnumeric` against the Unicode ones."""

import unittest
from operator import attrgetter

N = 300


class S:
    __slots__ = ("name", "age")

    def __init__(self, name, age):
        self.name = name
        self.age = age


class T:
    __slots__ = ("age", "name")

    def __init__(self, name, age):
        self.name = name
        self.age = age


class D:
    def __init__(self, name, age):
        self.name = name
        self.age = age


class Prop:
    __slots__ = ("_age",)

    def __init__(self, age):
        self._age = age

    @property
    def age(self):
        return -self._age


class Inner:
    def __init__(self, v):
        self.v = v


class Outer:
    def __init__(self, v):
        self.inner = Inner(v)


class SortAttrgetterTests(unittest.TestCase):
    def test_slots(self):
        rs = [S(str(i), (i * 7) % 13) for i in range(20)]
        for _ in range(N):
            out = sorted(rs, key=attrgetter("age"))
            self.assertEqual([r.age for r in out], sorted(r.age for r in rs))
            self.assertEqual(sorted(rs, key=attrgetter("name"))[0].name, "0")

    def test_mixed_classes(self):
        rs = []
        for i in range(30):
            cls = (S, T, D)[i % 3]
            rs.append(cls(str(i), (i * 5) % 11))
        rs.append(Prop(3))
        for _ in range(N):
            out = sorted(rs, key=attrgetter("age"))
            self.assertEqual([r.age for r in out], sorted(r.age for r in rs))

    def test_unset_slot(self):
        rs = [S("a", 1), S("b", 2)]
        u = S.__new__(S)
        u.name = "u"
        for _ in range(N // 10):
            with self.assertRaises(AttributeError):
                sorted(rs + [u], key=attrgetter("age"))

    def test_dotted_and_missing(self):
        os_ = [Outer(v) for v in (3, 1, 2)]
        self.assertEqual([o.inner.v for o in sorted(os_, key=attrgetter("inner.v"))], [1, 2, 3])
        with self.assertRaises(AttributeError):
            sorted([D("a", 1), D("b", 2)], key=attrgetter("missing"))

    def test_class_changed_between_sorts(self):
        rs = [S(str(i), 10 - i) for i in range(10)]
        self.assertEqual(sorted(rs, key=attrgetter("age"))[0].age, 1)
        S.age2 = property(lambda self: -self.age)
        try:
            self.assertEqual(sorted(rs, key=attrgetter("age2"))[0].age, 10)
        finally:
            del S.age2


class Weird:
    def __init__(self, v):
        self.v = v

    def __bool__(self):
        return self.v


class FilterLeafTests(unittest.TestCase):
    def test_predicates(self):
        ws = "alpha b3ta gamma 42 de-lta eps".split()
        for _ in range(N):
            self.assertEqual(list(filter(str.isalpha, ws)), ["alpha", "gamma", "eps"])
            self.assertEqual(list(filter(str.isdigit, ws)), ["42"])
            self.assertEqual(list(filter(str.isalnum, ws)), ["alpha", "b3ta", "gamma", "42", "eps"])
            self.assertEqual(list(filter(len, ["", "a", ""])), ["a"])
            self.assertEqual(list(filter(abs, [0, -1, 0, 2])), [-1, 2])

    def test_full_truth(self):
        for _ in range(N // 10):
            self.assertEqual(list(filter(tuple, [[], [1], (), "x"])), [[1], "x"])
            self.assertEqual(len(list(filter(Weird, [True, False, True]))), 2)

    def test_raise_and_consumption(self):
        it = iter(["a", 1, "b"])
        with self.assertRaises(TypeError):
            list(filter(str.isalpha, it))
        self.assertEqual(list(it), ["b"])
        f = filter(str.isalpha, ["a", "1", "b"])
        self.assertEqual(next(f), "a")
        self.assertEqual(list(f), ["b"])


class AsciiPredicateTests(unittest.TestCase):
    def test_against_unicode(self):
        cases = ["", "abc", "ABC", "a1", "12", "1.5", " ", "\t\n", "\x0b\x0c\r", "\x1c\x1d\x1e\x1f",
                 "a b", "_", "é", "aé", "é1", "١٢", "²", "½", " ", "a ", " \x85", "Ⅻ",
                 "x" * 40, "7" * 40, "\x00", "\x7f"]
        want = {
            "isalpha": [False, True, True, False, False, False, False, False, False, False,
                        False, False, True, True, False, False, False, False, False, False,
                        False, False, True, False, False, False],
            "isalnum": [False, True, True, True, True, False, False, False, False, False,
                        False, False, True, True, True, True, True, True, False, False,
                        False, True, True, True, False, False],
            "isspace": [False, False, False, False, False, False, True, True, True, True,
                        False, False, False, False, False, False, False, False, True, False,
                        True, False, False, False, False, False],
            "isdigit": [False, False, False, False, True, False, False, False, False, False,
                        False, False, False, False, False, True, True, False, False, False,
                        False, False, False, True, False, False],
            "isdecimal": [False, False, False, False, True, False, False, False, False, False,
                          False, False, False, False, False, True, False, False, False, False,
                          False, False, False, True, False, False],
            "isnumeric": [False, False, False, False, True, False, False, False, False, False,
                          False, False, False, False, False, True, True, True, False, False,
                          False, True, False, True, False, False],
        }
        for _ in range(N // 30):
            for name, expected in want.items():
                self.assertEqual([getattr(c, name)() for c in cases], expected, name)


if __name__ == "__main__":
    unittest.main()
