"""A named tuple (or any `tuple`, `list`, `str`, `bytes`, `int` or
`float` subclass that keeps its base's comparisons and operators, an
`IntEnum` or `StrEnum` member among them) compares and adds as its
payload when a builtin asks: `sorted`, `max`, `min`, `sum`, `in`,
`list.index`, `bisect`, the `operator` functions. An immutable value's
subclass instance remembers its hash. Overrides still decide."""

import bisect
import collections
import enum
import functools
import operator
import unittest

N = 200

Point = collections.namedtuple("Point", "x y")
Other = collections.namedtuple("Other", "x y")


class TS(tuple):
    pass


class LS(list):
    pass


class Backwards(tuple):
    def __lt__(self, other):
        return tuple.__gt__(self, other)


class NeverEqual(tuple):
    def __eq__(self, other):
        return False

    __hash__ = tuple.__hash__


class Reflected(tuple):
    """A subclass whose reflected comparison answers first."""

    def __gt__(self, other):
        return "reflected"


class Hashed(tuple):
    calls = 0

    def __hash__(self):
        Hashed.calls += 1
        return 7


class Name(str):
    pass


class Count(int):
    pass


PTS = [Point(i * 7 % 13, i) for i in range(20)]
RAW = [(p.x, p.y) for p in PTS]


class Ordering(unittest.TestCase):
    def test_sorted_and_extremes(self):
        for _ in range(N):
            got = (sorted(PTS), max(PTS), min(PTS), sorted(PTS, reverse=True)[0])
        self.assertEqual([tuple(p) for p in got[0]], sorted(RAW))
        self.assertIs(type(got[0][0]), Point)
        self.assertEqual((got[1], got[2], got[3]), (max(RAW), min(RAW), max(RAW)))
        self.assertIs(got[1], PTS[RAW.index(max(RAW))])

    def test_mixed_with_plain_tuples_and_other_classes(self):
        mixed = [Point(2, 1), (1, 5), Other(1, 2), TS((3, 0)), (2, 0)]
        for _ in range(N):
            got = sorted(mixed)
        self.assertEqual([tuple(x) for x in got], [(1, 2), (1, 5), (2, 0), (2, 1), (3, 0)])
        self.assertEqual([type(x) for x in got], [Other, tuple, tuple, Point, TS])
        for _ in range(N):
            eq = (Point(1, 2) == (1, 2), (1, 2) == Point(1, 2), Point(1, 2) == Other(1, 2), Point(1, 2) != (1, 3),
                  Point(1, 2) < (1, 3), (1, 1) < Point(1, 2), Point(1, 2) <= Other(1, 2), Point(1, 2) == [1, 2])
        self.assertEqual(eq, (True, True, True, True, True, True, True, False))

    def test_search(self):
        s = sorted(PTS)
        for _ in range(N):
            got = (PTS[7] in PTS, (PTS[7].x, PTS[7].y) in PTS, Point(99, 99) in PTS, PTS.index(Point(*RAW[15])),
                   PTS.count(RAW[3]), bisect.bisect_left(s, PTS[3]), bisect.bisect_right(s, RAW[3]))
        self.assertEqual(got[:5], (True, True, False, 15, 1))
        self.assertEqual(got[5], sorted(RAW).index(RAW[3]))
        self.assertEqual(got[6], sorted(RAW).index(RAW[3]) + 1)

    def test_list_subclasses(self):
        xs = [LS([3, 1]), LS([1, 2]), [2, 0], LS([1, 1])]
        for _ in range(N):
            got = (sorted(xs), max(xs), LS([1, 2]) == [1, 2], [1, 2] == LS([1, 2]), LS([1]) < LS([1, 0]),
                   LS([1, 2]) in xs, LS([1, 2]) == (1, 2))
        self.assertEqual(got[0], [[1, 1], [1, 2], [2, 0], [3, 1]])
        self.assertEqual(got[1:], ([3, 1], True, True, True, True, False))

    def test_unorderable_items_raise(self):
        for _ in range(20):
            with self.assertRaises(TypeError):
                sorted([Point(1, "a"), Point(1, 2)])
            with self.assertRaises(TypeError):
                max(Point(1, None), Point(1, 2))
            with self.assertRaises(TypeError):
                Point(1, 2) < [1, 2]
            self.assertEqual(sorted([Point(1, "a"), Point(0, 2)]), [(0, 2), (1, "a")])

    def test_overrides_decide(self):
        xs = [Backwards((1,)), Backwards((3,)), Backwards((2,))]
        for _ in range(N):
            got = (sorted(xs), NeverEqual((1,)) in [NeverEqual((1,))], [NeverEqual((1,))].count(NeverEqual((1,))),
                   (1, 2) < Reflected((0, 0)), Point(1, 2) < Reflected((0, 0)), max(xs))
        self.assertEqual([tuple(x) for x in got[0]], [(3,), (2,), (1,)])
        # (A subclass of the left operand's class answers first; `Reflected`
        # subclasses `tuple`, not `Point`.)
        self.assertEqual(got[1:5], (False, 0, "reflected", False))
        # (`max` asks `__gt__`, which `Backwards` keeps.)
        self.assertEqual(tuple(got[5]), (3,))
        self.assertEqual(tuple(min(xs)), (3,))

    def test_class_edit_is_seen(self):
        class Late(tuple):
            pass

        xs = [Late((2,)), Late((1,))]
        for _ in range(N):
            self.assertEqual([tuple(x) for x in sorted(xs)], [(1,), (2,)])
        Late.__lt__ = lambda self, other: tuple.__gt__(self, other)
        for _ in range(N):
            self.assertEqual([tuple(x) for x in sorted(xs)], [(2,), (1,)])
        del Late.__lt__
        self.assertEqual([tuple(x) for x in sorted(xs)], [(1,), (2,)])


class Hashes(unittest.TestCase):
    def test_sets_and_dicts(self):
        for _ in range(N):
            got = (len(set(PTS)), len({p: 1 for p in PTS}), PTS[5] in set(PTS), RAW[5] in set(PTS),
                   {Point(1, 2): "a"}[(1, 2)], {(1, 2): "b"}[Other(1, 2)], hash(Point(1, 2)) == hash((1, 2)),
                   len({Point(1, 2), Other(1, 2), (1, 2), TS((1, 2))}))
        self.assertEqual(got, (20, 20, True, True, "a", "b", True, 1))

    def test_str_and_int_subclasses(self):
        names = [Name("n%d" % (i % 5)) for i in range(20)]
        counts = [Count(i % 4) for i in range(20)]
        for _ in range(N):
            got = (len(set(names)), len(set(counts)), {Name("k"): 1}["k"], {3: "x"}[Count(3)],
                   hash(Name("abc")) == hash("abc"), hash(Count(-1)) == hash(-1), Name("n1") in set(names))
        self.assertEqual(got, (5, 4, 1, "x", True, True, True))

    def test_unhashable_payload(self):
        bad = Point(1, [])
        for _ in range(20):
            with self.assertRaises(TypeError):
                hash(bad)
            with self.assertRaises(TypeError):
                {bad}
        bad.y.append(1)
        with self.assertRaises(TypeError):
            {bad: 1}

    def test_custom_hash_is_asked_once_a_value(self):
        Hashed.calls = 0
        h = Hashed((1, 2))
        for _ in range(N):
            s = {h}
            d = {h: 1}
            hit = h in s
        self.assertTrue(hit)
        self.assertEqual(hash(h), 7)
        self.assertLessEqual(Hashed.calls, 3 * N + 1)
        self.assertGreaterEqual(Hashed.calls, 1)

    def test_list_subclass_is_unhashable(self):
        for _ in range(20):
            with self.assertRaises(TypeError):
                hash(LS([1]))
            with self.assertRaises(TypeError):
                {LS([1])}


class Ratio(float):
    pass


class Blob(bytes):
    pass


class Level(enum.IntEnum):
    LOW = 1
    MID = 2
    HIGH = 3


class Tag(enum.StrEnum):
    X = "x"
    Y = "y"
    Z = "z"


class Loud(int):
    def __lt__(self, other):
        return "lt"

    def __add__(self, other):
        return "add"

    def __eq__(self, other):
        return "eq"

    __hash__ = int.__hash__


class Scalars(unittest.TestCase):
    def test_str_and_bytes_subclasses(self):
        names = [Name("n%d" % (i * 7 % 13)) for i in range(20)]
        raw = [str(n) for n in names]
        blobs = [Blob(b"b%d" % (i * 5 % 7)) for i in range(10)]
        for _ in range(N):
            got = (sorted(names), max(names), min(names), names[7] in names, "n5" in names, Name("zz") in names,
                   names.index("n1"), names.count(Name("n0")), bisect.bisect_left(sorted(names), "n5"),
                   sorted(blobs)[0], max(blobs), Name("a") == "a", "a" == Name("a"), Name("a") < "b",
                   Name("a") == b"a", Blob(b"a") == b"a", Name("a") != Name("a"))
        self.assertEqual(got[0], sorted(raw))
        self.assertIs(type(got[0][0]), Name)
        self.assertEqual(got[1:9], (max(raw), min(raw), True, True, False, raw.index("n1"), raw.count("n0"),
                                    sorted(raw).index("n5")))
        self.assertEqual(got[9:], (b"b0", b"b6", True, True, True, False, True, False))

    def test_int_and_float_subclasses(self):
        counts = [Count(i * 7 % 13) for i in range(20)]
        raw = [int(c) for c in counts]
        ratios = [Ratio(i * 7 % 13 / 4) for i in range(20)]
        for _ in range(N):
            got = (sorted(counts), max(counts), min(counts), sum(counts), sum(counts, Count(5)), sum(ratios),
                   counts[4] in counts, 6 in counts, 6.0 in counts, counts.index(Count(3)), sorted(ratios)[-1],
                   functools.reduce(operator.mul, counts[:5]), operator.add(Count(2), 3), operator.sub(3, Count(2)),
                   operator.truediv(Count(1), Ratio(4.0)), Count(2) ** Count(3), Count(7) // 2, Count(7) % Ratio(2.5),
                   Count(3) == 3.0, Ratio(2.0) == 2, Count(1) == True, Ratio("nan") == Ratio("nan"),
                   Count(5) < Ratio(5.5), 5.5 > Count(5))
        self.assertEqual(got[0], sorted(raw))
        self.assertIs(type(got[0][0]), Count)
        self.assertEqual(got[1:4], (max(raw), min(raw), sum(raw)))
        self.assertIs(type(got[3]), int)
        self.assertEqual(got[4:11], (sum(raw) + 5, sum(float(r) for r in ratios), True, True, True, raw.index(3),
                                     max(float(r) for r in ratios)))
        self.assertEqual(got[11:18], (functools.reduce(operator.mul, raw[:5]), 5, 1, 0.25, 8, 3, 2.0))
        self.assertEqual(got[18:], (True, True, True, False, True, True))
        for value in (got[12], got[13], got[15], got[16]):
            self.assertIs(type(value), int)

    def test_enum_members(self):
        levels = [Level(1 + i % 3) for i in range(12)]
        tags = [Tag("xyz"[i % 3]) for i in range(12)]
        for _ in range(N):
            got = (sorted(levels)[0], sorted(levels)[-1], max(levels), min(levels), sum(levels), Level.MID in levels,
                   2 in levels, levels.count(Level.LOW), levels.index(3), sorted(tags)[0], max(tags), "y" in tags,
                   tags.index(Tag.Z), "".join(sorted(tags)[:3]), Level.LOW < Level.HIGH, Level.MID == 2,
                   Tag.X == "x", Level.LOW + Level.MID, operator.add(Level.HIGH, 1), max(Level.LOW, 2, Level.HIGH))
        self.assertIs(got[0], Level.LOW)
        self.assertIs(got[1], Level.HIGH)
        self.assertIs(got[2], Level.HIGH)
        self.assertEqual(got[4:9], (24, True, True, 4, 2))
        self.assertIs(type(got[4]), int)
        self.assertIs(got[9], Tag.X)
        self.assertEqual(got[10:], (Tag.Z, True, 2, "xxx", True, True, True, 3, 4, Level.HIGH))
        self.assertIs(type(got[17]), int)

    def test_int_and_float_calls(self):
        import decimal

        class Whole(int):
            def __int__(self):
                return 99

            def __float__(self):
                return 9.5

        d = decimal.Decimal("7.75")
        c, r, lvl, w = Count(5), Ratio(2.75), Level.HIGH, Whole(3)
        big = Count(10**30)
        for _ in range(N):
            got = (int(c), float(c), int(r), float(r), int(lvl), float(lvl), int(d), float(d), int(w), float(w),
                   int(big), int(Ratio(-2.75)), float(Count(-4)))
        self.assertEqual(got, (5, 5.0, 2, 2.75, 3, 3.0, 7, 7.75, 99, 9.5, 10**30, -2, -4.0))
        self.assertEqual([type(x) for x in got],
                         [int, float, int, float, int, float, int, float, int, float, int, int, float])
        for _ in range(20):
            self.assertEqual(float(big), 1e30)
            with self.assertRaises(ValueError):
                int(Ratio("nan"))
            with self.assertRaises(OverflowError):
                int(Ratio("inf"))
            with self.assertRaises(ValueError):
                int(decimal.Decimal("NaN"))
            with self.assertRaises(TypeError):
                int(Name("x"), 10, 2)
            self.assertEqual(int(Name("42")), 42)
            self.assertEqual(float(Name("1.5")), 1.5)
            self.assertEqual(int(Count(7)), 7)

    def test_operators_on_payloads(self):
        class Shout(str):
            def __add__(self, other):
                return "shout"

            def __neg__(self):
                return "no"

        class Right(str):
            def __radd__(self, other):
                return "right"

        class Minus(int):
            def __neg__(self):
                return "minus"

            def __pos__(self):
                return "plus"

        a, b, c, lvl, blob = Name("ab"), Name("cd"), Count(5), Level.MID, Blob(b"xy")
        for _ in range(N):
            got = (a + b, a + "!", "!" + a, a * 2, 2 * a, blob + b"z", blob * 2, -c, +c, -lvl, +lvl, -Ratio(1.5),
                   -Count(-(2**63)), Shout("x") + "y", "y" + Right("x"), a + Right("x"), -Minus(1), +Minus(1),
                   Tag.X + Tag.Y, Tag.X * 3)
        self.assertEqual(got, ("abcd", "ab!", "!ab", "abab", "abab", b"xyz", b"xyxy", -5, 5, -2, 2, -1.5, 2**63,
                               "shout", "right", "right", "minus", "plus", "xy", "xxx"))
        for value in got[:5] + got[18:]:
            self.assertIs(type(value), str)
        for value in got[5:7]:
            self.assertIs(type(value), bytes)
        for value in got[7:11]:
            self.assertIs(type(value), int)
        self.assertIs(type(got[11]), float)
        for _ in range(20):
            with self.assertRaises(TypeError):
                a + 1
            with self.assertRaises(TypeError):
                a + blob
            with self.assertRaises(TypeError):
                -a
            with self.assertRaises(TypeError):
                a * 1.5

    def test_value_subclass_keys_in_comprehensions(self):
        names = [Name("n%d" % (i % 5)) for i in range(20)]
        levels = [Level(1 + i % 3) for i in range(12)]
        for _ in range(N):
            d = {n: i for i, n in enumerate(names)}
            e = {lvl: lvl.name for lvl in levels}
            s = {t for t in (Tag.X, Tag.Y, Tag.X)}
            hit = (d[Name("n3")], d["n4"], e[Level.MID], e[3], Tag.Y in s, "x" in s, Name("zz") in d)
        self.assertEqual(len(d), 5)
        self.assertEqual(list(d.values()), [15, 16, 17, 18, 19])
        self.assertIs(type(next(iter(d))), Name)
        self.assertEqual(hit, (18, 19, "MID", "HIGH", True, True, False))
        self.assertEqual(e, {1: "LOW", 2: "MID", 3: "HIGH"})

    def test_errors_surface(self):
        for _ in range(20):
            with self.assertRaises(ZeroDivisionError):
                operator.truediv(Count(1), Count(0))
            with self.assertRaises(TypeError):
                sorted([Count(1), Name("a")])
            with self.assertRaises(TypeError):
                sum([Name("a"), Name("b")])
            with self.assertRaises(TypeError):
                operator.add(Count(1), Name("a"))
            with self.assertRaises(TypeError):
                max(Level.LOW, Tag.X)
            self.assertFalse(Count(1) == Name("1"))
            self.assertNotIn(Name("1"), [Count(1), 1, 1.0])

    def test_overrides_decide(self):
        xs = [Loud(2), Loud(1)]
        for _ in range(N):
            got = (Loud(1) < Loud(2), operator.add(Loud(1), 2), sum([Loud(1)], Loud(0)), Loud(1) == 1,
                   1 < Loud(2), Loud(5) in [Loud(9)], max(Loud(1), Loud(2)), 3 + Loud(1))
        self.assertEqual(got[:6], ("lt", "add", "add", "eq", True, True))
        self.assertEqual(int(got[6]), 2)
        self.assertEqual(got[7], 4)
        self.assertEqual(sorted(int(x) for x in sorted(xs)), [1, 2])

    def test_hash_and_keys(self):
        for _ in range(N):
            got = (len({Level.LOW, Level.MID, Level.LOW, 1}), {Level.MID: "m"}[2], {Tag.X: 1}["x"], {"y": 2}[Tag.Y],
                   hash(Level.HIGH) == hash(3), hash(Tag.Z) == hash("z"), len({Ratio(1.0), Count(1), 1, True}),
                   Blob(b"k") in {b"k"}, {Blob(b"k"): 1}[b"k"])
        self.assertEqual(got, (2, "m", 1, 2, True, True, 1, True, 1))

    def test_unhashable_subclasses_stay_unhashable(self):
        class NoHashStr(str):
            __hash__ = None

        class EqOnlyStr(str):
            def __eq__(self, other):
                return str.__eq__(self, other)

        class NoHashInt(int):
            __hash__ = None

        class EqOnlyBytes(bytes):
            def __eq__(self, other):
                return bytes.__eq__(self, other)

        class NoHashFloat(float):
            __hash__ = None

        for _ in range(3):
            for value in (NoHashStr("x"), EqOnlyStr("x"), NoHashInt(3), EqOnlyBytes(b"x"), NoHashFloat(1.5)):
                with self.subTest(cls=type(value).__name__):
                    with self.assertRaises(TypeError):
                        hash(value)
                    with self.assertRaises(TypeError):
                        {value: 1}
                    with self.assertRaises(TypeError):
                        {value}
                    with self.assertRaises(TypeError):
                        value in {"x": 1, 3: 2}
                    with self.assertRaises(TypeError):
                        {"x": 1}[value]
                    with self.assertRaises(TypeError):
                        {1, 2}.add(value)

    def test_custom_hash_decides(self):
        class Odd(str):
            def __hash__(self):
                return 7

        class Counting(int):
            calls = 0

            def __hash__(self):
                Counting.calls += 1
                return int.__hash__(self)

        for _ in range(N):
            got = (hash(Odd("a")), hash(Odd("b")), {Odd("a"): 1}.get("a"), Odd("a") in {Odd("a")})
        self.assertEqual(got, (7, 7, None, True))
        c = Counting(5)
        before = Counting.calls
        d = {c: 1}
        self.assertEqual((d[5], Counting.calls > before), (1, True))


class ReflectedFirst(unittest.TestCase):
    """A subclass's instance on the right has its reflected comparison run
    first, so the items compare right against left."""

    def test_items_see_the_subclass_first(self):
        log = []

        class Probe:
            def __init__(self, name):
                self.name = name

            def __eq__(self, other):
                log.append((self.name, other.name))
                return True

            __hash__ = None

        class L(list):
            pass

        class L2(L):
            pass

        class T(tuple):
            pass

        a, b = Probe("a"), Probe("b")
        cases = [
            (lambda: [a] == L([b]), ("b", "a")),
            (lambda: L([a]) == [b], ("a", "b")),
            (lambda: L([a]) == L([b]), ("a", "b")),
            (lambda: L([a]) == L2([b]), ("b", "a")),
            (lambda: L2([a]) == L([b]), ("a", "b")),
            (lambda: (a,) == T((b,)), ("b", "a")),
            (lambda: T((a,)) == (b,), ("a", "b")),
            (lambda: [a] != L([b]), ("b", "a")),
            (lambda: [a] <= L([b]), ("b", "a")),
            (lambda: (a,) >= T((b,)), ("b", "a")),
        ]
        for _ in range(3):
            for i, (compare, order) in enumerate(cases):
                log.clear()
                compare()
                self.assertEqual(log, [order], i)

    def test_mirrored_orderings(self):
        class L(list):
            pass

        class T(tuple):
            pass

        for _ in range(N):
            got = ([1, 2] < L([1, 3]), [1, 3] < L([1, 2]), [1, 2] >= L([1, 2, 0]), (1, 2) > T((1, 1)),
                   (1,) <= T((1,)), sorted([[2], L([1]), [0]]), max([(1, 2), T((1, 3)), (0, 9)]),
                   L([1]) in [[1]], [1] in [L([1])], [[1], L([1])].count([1]))
        self.assertEqual(got, (True, False, False, True, True, [[0], [1], [2]], (1, 3), True, True, 2))


if __name__ == "__main__":
    unittest.main()
