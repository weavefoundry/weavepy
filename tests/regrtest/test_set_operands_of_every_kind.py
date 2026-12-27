"""Set methods and operators with operands of every kind.

Each item of the other operand is hashed and looked up as it comes, with
no copy of either side: the answers, what was done before an item failed,
and which side's method runs must be a plain loop's.
"""

import collections
import itertools
import operator
import unittest


class Key:
    """Equal by value, through Python code."""

    def __init__(self, n):
        self.n = n

    def __hash__(self):
        return self.n % 7

    def __eq__(self, other):
        return isinstance(other, Key) and self.n == other.n

    def __repr__(self):
        return "Key(%d)" % self.n


class SetSub(set):
    pass


class FrozenSub(frozenset):
    pass


class DictSub(dict):
    pass


class Reflected(set):
    def __ror__(self, other):
        return "ror"

    def __rsub__(self, other):
        return "rsub"


VALUES = [
    list(range(12)),
    [str(i) for i in range(12)],
    [Key(i) for i in range(12)],
    [(i, Key(i)) for i in range(12)],
    [2**70 + i for i in range(12)],
    [0, 1, True, 1.0, 2.5, None, "a", b"a", 2**80, (1, 2), frozenset([1]), Key(3)],
]


def kinds(xs):
    """Operands holding `xs`, each made anew."""
    return [
        lambda: list(xs),
        lambda: tuple(xs),
        lambda: set(xs),
        lambda: frozenset(xs),
        lambda: SetSub(xs),
        lambda: FrozenSub(xs),
        lambda: dict.fromkeys(xs),
        lambda: DictSub.fromkeys(xs),
        lambda: collections.OrderedDict.fromkeys(xs),
        lambda: collections.defaultdict(int, dict.fromkeys(xs, 0)),
        lambda: dict.fromkeys(xs).keys(),
        lambda: {i: x for i, x in enumerate(xs)}.values(),
        lambda: iter(xs),
        lambda: (x for x in xs),
        lambda: collections.deque(xs),
        lambda: map(lambda x: x, xs),
    ]


def holds(xs, x):
    return any(x is y or x == y for y in xs)


class Methods(unittest.TestCase):
    def check(self, got, want):
        self.assertEqual(len(got), len(want))
        for x in want:
            self.assertTrue(holds(got, x), x)

    def test_against_loops(self):
        for xs in VALUES:
            own = xs[:7]
            for other in ([], xs[4:], xs[9:], xs, xs[2:4]):
                both = [x for x in set(own) if holds(other, x)]
                left = [x for x in set(own) if not holds(other, x)]
                right = [x for x in set(other) if not holds(own, x)]
                for make in kinds(other):
                    for kind in (set, frozenset, SetSub, FrozenSub):
                        s = kind(own)
                        self.check(s.union(make()), list(s) + right)
                        self.check(s.intersection(make()), both)
                        self.check(s.difference(make()), left)
                        self.check(s.symmetric_difference(make()), left + right)
                        self.assertIs(s.isdisjoint(make()), not both)
                        self.assertIs(s.issubset(make()), not left)
                        self.assertIs(s.issuperset(make()), not right)
                        self.assertEqual(len(s), len(set(own)))
                    for name, want in (
                            ("update", list(set(own)) + right),
                            ("intersection_update", both),
                            ("difference_update", left),
                            ("symmetric_difference_update", left + right)):
                        for kind in (set, SetSub):
                            s = kind(own)
                            self.assertIsNone(getattr(s, name)(make()))
                            self.check(s, want)

    def test_dict_views(self):
        for xs in VALUES:
            d = dict.fromkeys(xs[:7])
            keys = d.keys()
            for other in ([], xs[4:], xs[9:], xs):
                both = [x for x in d if holds(other, x)]
                for make in kinds(other):
                    self.assertIs(keys.isdisjoint(make()), not both)
                    self.check(keys & make(), both)
                    self.check(keys - make(), [x for x in d if not holds(other, x)])
            items = d.items()
            self.assertTrue(items.isdisjoint([(object(), 1), 5, (1, 2, 3)]))
            self.assertFalse(items.isdisjoint([(xs[0], None)]))

    def test_unhashable_item_midway(self):
        s = {1, 2, 3}
        with self.assertRaises(TypeError):
            s.update([7, 8, [], 9])
        self.assertEqual(s, {1, 2, 3, 7, 8})
        with self.assertRaises(TypeError):
            s.difference_update([1, [], 2])
        self.assertEqual(s, {2, 3, 7, 8})
        for name in ("issuperset", "difference"):
            with self.assertRaises(TypeError):
                getattr(s, name)([2, 3, 7, 8, {}])
        self.assertFalse(s.isdisjoint([2, []]))
        self.assertEqual(s, {2, 3, 7, 8})

    def test_intersection_stops_with_every_item_found(self):
        for s in ({2, 3}, frozenset([Key(1), 2]), SetSub("ab")):
            got = []

            def items():
                for x in [9, *s, 7]:
                    got.append(x)
                    yield x

            self.assertEqual(s.intersection(items()), s)
            self.assertNotIn(7, got)
        self.assertEqual({2, 5}.intersection(itertools.count()), {2, 5})

        def endless():
            n = 0
            while True:
                yield n
                n += 1

        for kind in (set, frozenset, SetSub, FrozenSub):
            s = kind([2, 5])
            self.assertFalse(s.isdisjoint(endless()))
            self.assertFalse(s.issuperset(endless()))
            got = s.intersection(endless())
            self.assertEqual(got, {2, 5})
            self.assertIs(type(got), set if issubclass(kind, set) else frozenset)
        self.assertFalse({2: 0}.keys().isdisjoint(endless()))
        self.assertEqual({2, 3}.intersection([2, 3, []]), {2, 3})
        with self.assertRaises(TypeError):
            {2, 3}.intersection([2, [], 3])

    def test_operand_that_raises_midway(self):
        def items():
            yield 5
            raise KeyError("midway")

        s = {1}
        with self.assertRaises(KeyError):
            s.update(items())
        self.assertEqual(s, {1, 5})
        with self.assertRaises(KeyError):
            s.symmetric_difference_update(items())

    def test_equality_that_raises_or_changes_the_set(self):
        class Bad:
            def __hash__(self):
                return 1

            def __eq__(self, other):
                raise ZeroDivisionError

        for name in ("update", "difference_update", "intersection",
                     "issuperset", "isdisjoint", "union", "difference"):
            with self.assertRaises(ZeroDivisionError):
                getattr({1, 2}, name)([Bad()])

        class Grows:
            def __init__(self, s):
                self.s = s

            def __hash__(self):
                return 1

            def __eq__(self, other):
                self.s.update(range(100, 200))
                return False

        s = {1}
        s.update([Grows(s)])
        self.assertEqual(len(s), 102)

    def test_self_as_operand(self):
        s = {1, 2, 3}
        s.update(s)
        self.assertEqual(s, {1, 2, 3})
        s.symmetric_difference_update(s)
        self.assertEqual(s, set())
        s = {1, 2, 3}
        s -= s
        self.assertEqual(s, set())


class Operators(unittest.TestCase):
    def test_statement_with_a_set_changes_it(self):
        for kind in (set, frozenset, SetSub, FrozenSub):
            for name, want in (("ior", {1, 2, 3}), ("iand", {2}),
                               ("isub", {1}), ("ixor", {1, 3})):
                s = t = {1, 2}
                s = getattr(operator, name)(s, kind([2, 3]))
                self.assertIs(s, t)
                self.assertEqual(s, want)

    def test_statement_with_a_view_makes_a_set(self):
        d = {2: 0, 3: 0}
        for name, want in (("ior", {1, 2, 3}), ("iand", {2}),
                           ("isub", {1}), ("ixor", {1, 3})):
            s = t = {1, 2}
            s = getattr(operator, name)(s, d.keys())
            self.assertIsNot(s, t)
            self.assertEqual(t, {1, 2})
            self.assertEqual(s, want)

    def test_statement_words_its_error(self):
        for other, name in (([1], "list"), (5, "int")):
            with self.assertRaises(TypeError) as cm:
                s = {1}
                s |= other
            self.assertEqual(
                str(cm.exception),
                "unsupported operand type(s) for |=: 'set' and '%s'" % name)

    def test_which_side_runs(self):
        r = Reflected([1])
        self.assertEqual({5} | r, "ror")
        self.assertEqual({5} - r, "rsub")
        # (Not a subclass of the left side's type: its own runs first.)
        self.assertEqual(frozenset([5]) | r, frozenset([1, 5]))
        s = {5}
        s |= r
        self.assertEqual(s, {1, 5})
        self.assertIs(type(s), set)

    def test_comparisons_with_views(self):
        view = {1: 0, 2: 0}.keys()
        for kind in (set, frozenset, SetSub, FrozenSub):
            self.assertTrue(kind([1, 2]) == view and view == kind([1, 2]))
            self.assertTrue(kind([1]) < view and view > kind([1]))
            self.assertTrue(kind([1, 2]) >= view and view <= kind([1, 2]))
            self.assertFalse(kind([3]) <= view or view <= kind([3]))
        self.assertTrue(SetSub([1]) != view)

    def test_subclass_operators(self):
        for kind in (SetSub, FrozenSub):
            s = kind([1, 2, 3])
            self.assertEqual(s | {4}, {1, 2, 3, 4})
            self.assertEqual({3, 4} & s, {3})
            self.assertEqual(s - {1}, {2, 3})
            self.assertEqual({1, 9} ^ s, {2, 3, 9})
            self.assertTrue(s > {1} and {1} < s and s >= s and not s < s)
            with self.assertRaises(TypeError):
                s | [1]
            with self.assertRaises(TypeError):
                s < [1]


if __name__ == "__main__":
    unittest.main()
