"""Equality of tuple-subclass instances, `obj.__dict__` reads and min/max
of instances in hot loops, where compiled code takes shortcuts."""

import collections
import unittest

Pt = collections.namedtuple("Pt", "x y")
Other = collections.namedtuple("Other", "x y")


class SubPt(Pt):
    __slots__ = ()


class LoudPt(Pt):
    __slots__ = ()
    calls = 0

    def __eq__(self, other):
        LoudPt.calls += 1
        return tuple(self) == tuple(other)

    __hash__ = Pt.__hash__


class NePt(Pt):
    __slots__ = ()

    def __ne__(self, other):
        return "ne"


class LtPt(Pt):
    __slots__ = ()

    def __lt__(self, other):
        return "lt"


class Stack(list):
    pass


class Item:
    def __init__(self, v):
        self.v = v

    def __lt__(self, other):
        return self.v < other.v


class Rev:
    def __init__(self, v):
        self.v = v

    def __gt__(self, other):
        return self.v > other.v


def loop(f, n=400):
    out = None
    for _ in range(n):
        out = f()
    return out


class NamedTupleEquality(unittest.TestCase):
    def test_equal_and_unequal(self):
        pts = [Pt(i % 5, i % 3) for i in range(30)]
        a = Pt(1, 1)

        def run():
            eq = ne = 0
            for p in pts:
                if p == a:
                    eq += 1
                if p != a:
                    ne += 1
            return eq, ne

        self.assertEqual(loop(run), (2, 28))

    def test_against_plain_tuple_and_other_class(self):
        a = Pt(1, 2)

        def run():
            return (a == (1, 2), (1, 2) == a, a == Other(1, 2), a != Other(1, 2),
                    a == SubPt(1, 2), SubPt(1, 2) == a, a == [1, 2], a == Pt(1, 3))

        self.assertEqual(loop(run), (True, True, True, False, True, True, False, False))

    def test_python_eq_runs(self):
        a, b = LoudPt(1, 2), LoudPt(1, 2)
        LoudPt.calls = 0

        def run():
            return a == b

        self.assertIs(loop(run, 300), True)
        self.assertEqual(LoudPt.calls, 300)

    def test_python_ne_and_lt_answers(self):
        a, b = NePt(1, 2), NePt(1, 2)
        c, d = LtPt(1, 2), LtPt(1, 3)

        def run():
            return (a != b, a == b, c < d, c == d, c <= d)

        self.assertEqual(loop(run), ("ne", True, "lt", False, True))

    def test_method_added_later(self):
        class P(collections.namedtuple("P", "x y")):
            __slots__ = ()

        a, b = P(1, 2), P(1, 2)

        def run():
            return a == b, a < b

        self.assertEqual(loop(run), (True, False))
        P.__eq__ = lambda self, other: "patched"
        P.__lt__ = lambda self, other: "less"
        self.assertEqual(loop(run), ("patched", "less"))
        del P.__eq__, P.__lt__
        self.assertEqual(loop(run), (True, False))

    def test_identity_shortcut_and_nan(self):
        nan = float("nan")
        a, b = Pt(nan, 1), Pt(nan, 1)
        c = Pt(float("nan"), 1)

        def run():
            return a == b, a == c, a != c

        self.assertEqual(loop(run), (True, False, True))

    def test_items_with_python_eq(self):
        class Loose:
            def __eq__(self, other):
                return True

            __hash__ = None

        a, b = Pt(Loose(), 1), Pt(3, 1)

        def run():
            return a == b, b == a, a != b

        self.assertEqual(loop(run), (True, True, False))

    def test_list_subclass(self):
        a, b, c = Stack([1, 2]), Stack([1, 2]), Stack([1, 3])

        def run():
            return a == b, a == c, a != c, a < c, a == [1, 2]

        self.assertEqual(loop(run), (True, False, True, True, True))

    def test_membership_and_index(self):
        pts = [Pt(i, i + 1) for i in range(12)]

        def run():
            return Pt(7, 8) in pts, pts.index(Pt(9, 10)), pts.count(Pt(3, 4)), Pt(0, 0) in pts

        self.assertEqual(loop(run), (True, 9, 1, False))


class DictReads(unittest.TestCase):
    def test_same_dict_each_read(self):
        class C:
            def __init__(self, v):
                self.v = v

        objs = [C(i) for i in range(10)]

        def run():
            t = 0
            for o in objs:
                d = o.__dict__
                t += d["v"]
                if d is not o.__dict__:
                    return -1
            return t

        self.assertEqual(loop(run), 45)

    def test_store_through_dict(self):
        class C:
            pass

        o = C()

        def run():
            o.__dict__["n"] = o.__dict__.get("n", 0) + 1
            return o.n

        self.assertEqual(loop(run, 250), 250)

    def test_classes_alternate(self):
        class A:
            def __init__(self):
                self.a = 1

        class B:
            __slots__ = ("b", "__dict__")

            def __init__(self):
                self.b = 2
                self.c = 3

        class S:
            __slots__ = ("s",)

        objs = [A(), B(), A(), B()]

        def run():
            return [sorted(o.__dict__) for o in objs]

        self.assertEqual(loop(run), [["a"], ["c"], ["a"], ["c"]])

        def bad():
            return S().__dict__

        for _ in range(200):
            with self.assertRaises(AttributeError):
                bad()

    def test_property_named_dict(self):
        class P:
            @property
            def __dict__(self):
                return {"fake": 1}

        class Q:
            pass

        objs = [Q(), P(), Q(), P()]

        def run():
            return [len(o.__dict__) for o in objs]

        self.assertEqual(loop(run), [0, 1, 0, 1])

    def test_class_changes_under_site(self):
        class C:
            pass

        o = C()
        o.x = 1

        def run():
            return o.__dict__

        self.assertEqual(loop(run), {"x": 1})
        C.__dict__  # the class's mapping, not the instance's
        C.extra = 5
        self.assertEqual(loop(run), {"x": 1})
        C.__getattribute__ = lambda self, name: "hooked"
        self.assertEqual(loop(run), "hooked")
        del C.__getattribute__
        self.assertEqual(loop(run), {"x": 1})

    def test_dict_replaced(self):
        class C:
            pass

        o = C()
        o.x = 1

        def run():
            return o.__dict__

        first = loop(run)
        o.__dict__ = {"y": 2}
        second = loop(run)
        self.assertEqual((first, second, o.y), ({"x": 1}, {"y": 2}, 2))
        self.assertIs(second, o.__dict__)

    def test_stack_receiver(self):
        class C:
            def __init__(self, v):
                self.v = v

        def run():
            return sum(C(i).__dict__["v"] for i in range(8)) + len(C(1).__dict__)

        self.assertEqual(loop(run), 29)


class MinMaxOfInstances(unittest.TestCase):
    def test_python_lt(self):
        items = [Item((i * 7) % 11) for i in range(11)]

        def run():
            return min(items).v, max(items).v

        self.assertEqual(loop(run), (0, 10))

    def test_reflected_only(self):
        items = [Rev((i * 5) % 9) for i in range(9)]

        def run():
            return min(items).v, max(items).v

        self.assertEqual(loop(run), (0, 8))

    def test_unorderable_raises(self):
        class N:
            pass

        items = [N(), N()]
        for _ in range(200):
            with self.assertRaises(TypeError):
                min(items)

    def test_named_tuples_and_mixed(self):
        pts = [Pt((i * 3) % 7, i) for i in range(7)]

        def run():
            return min(pts), max(pts), min(pts + [(0, -1)]), max([(9, 9)] + pts)

        self.assertEqual(loop(run), (Pt(0, 0), Pt(6, 2), (0, -1), (9, 9)))

    def test_first_wins_on_ties(self):
        a, b = Item(1), Item(1)

        def run():
            return min([a, b]) is a, max([a, b]) is a, min(b, a) is b

        self.assertEqual(loop(run), (True, True, True))


if __name__ == "__main__":
    unittest.main()
