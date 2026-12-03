"""`map` over the `operator` getters and callers, and lambdas like them.

`list(map(itemgetter(1), pairs))`, `map(attrgetter("x"), objs)` and
`map(methodcaller("area"), shapes)` read each item's part (or call each
item's method) without going through the getter's own call: the shape is
read once for the whole `map`, an attribute's place is remembered for a
run of one class's instances, and a method is looked up once per class.
These tests pin what those shortcuts must not change: every kind of item
a getter can meet, items that raise, attributes that move, and classes
that change while the `map` runs.
"""

import unittest
from collections import namedtuple
from operator import attrgetter, itemgetter, methodcaller

N = 400


class Point:
    def __init__(self, x, y):
        self.x = x
        self.y = y

    def norm(self):
        return self.x * 2

    def add(self, v, w=0):
        return self.x + v + w

    def loop(self):
        total = 0
        for k in range(3):
            total += self.x + k
        return total


class Other:
    x = "class value"

    def norm(self):
        return "other"


class Slotted:
    __slots__ = ("x", "y")

    def __init__(self, x):
        self.x = x

    def norm(self):
        return -self.x


class Computed:
    def __init__(self, x):
        self._x = x

    @property
    def x(self):
        return self._x + 1000

    def norm(self):
        return self._x


class Fallback:
    def __getattr__(self, name):
        return "fallback " + name


class Getitem:
    def __getitem__(self, key):
        return ("got", key)


Pair = namedtuple("Pair", "x y")


def collect(f, items):
    out = []
    try:
        for value in map(f, items):
            out.append(value)
    except Exception as exc:  # noqa: BLE001
        out.append(type(exc).__name__)
    return out


class ItemGetters(unittest.TestCase):
    def test_sequences(self):
        pairs = [(i, i * 2, str(i)) for i in range(N)]
        for getter in (itemgetter(1), lambda t: t[1]):
            self.assertEqual(list(map(getter, pairs)), [i * 2 for i in range(N)])
        for getter in (itemgetter(-1), lambda t: t[-1]):
            self.assertEqual(list(map(getter, pairs)), [str(i) for i in range(N)])
        lists = [[i, i + 1] for i in range(N)]
        self.assertEqual(list(map(itemgetter(0), lists)), list(range(N)))
        self.assertEqual(list(map(itemgetter(1), ["ab", "cd", "xy"] * 50)), ["b", "d", "y"] * 50)
        self.assertEqual(list(map(itemgetter(0), [Pair(i, 0) for i in range(N)])), list(range(N)))

    def test_mixed_items(self):
        items = [(1, 2), [3, 4], "56", {1: "one"}, Getitem(), Pair(7, 8), b"xy", range(5, 9)]
        want = [2, 4, "6", "one", ("got", 1), 8, ord("y"), 6]
        for _ in range(60):
            self.assertEqual(list(map(itemgetter(1), items)), want)
            self.assertEqual(list(map(lambda t: t[1], items)), want)

    def test_misses_raise(self):
        self.assertEqual(collect(itemgetter(2), [(1, 2, 3), (4, 5)]), [3, "IndexError"])
        self.assertEqual(collect(itemgetter(1), [(1, 2), {}, (3, 4)]), [2, "KeyError"])
        self.assertEqual(collect(itemgetter(0), [(1,), 5]), [1, "TypeError"])
        self.assertEqual(collect(itemgetter("k"), [{"k": 1}, {"j": 2}]), [1, "KeyError"])
        self.assertEqual(collect(itemgetter("k"), [{"k": 1}, (1, 2)]), [1, "TypeError"])

    def test_string_keys(self):
        class Counted(dict):
            def __missing__(self, key):
                return "missing " + key

        class Loud(dict):
            def __getitem__(self, key):
                return "loud " + key

        rows = [{"k": i, "j": -i} for i in range(N)]
        for getter in (itemgetter("k"), lambda d: d["k"]):
            self.assertEqual(list(map(getter, rows)), list(range(N)))
        mixed = [{"k": 1}, Counted(), Counted(k=2), Loud(k=3), Getitem()]
        for _ in range(60):
            self.assertEqual(
                list(map(itemgetter("k"), mixed)),
                [1, "missing k", 2, "loud k", ("got", "k")],
            )

    def test_several_items_and_no_shortcut_shapes(self):
        pairs = [(i, i + 1, i + 2) for i in range(N)]
        self.assertEqual(list(map(itemgetter(0, 2), pairs)), [(i, i + 2) for i in range(N)])
        self.assertEqual(list(map(itemgetter(slice(0, 2)), pairs)), [(i, i + 1) for i in range(N)])
        self.assertEqual(list(map(itemgetter(True), pairs)), [i + 1 for i in range(N)])


class AttrGetters(unittest.TestCase):
    def test_one_class(self):
        points = [Point(i, -i) for i in range(N)]
        for getter in (attrgetter("x"), lambda p: p.x):
            self.assertEqual(list(map(getter, points)), list(range(N)))
        self.assertEqual(list(map(attrgetter("y"), points)), [-i for i in range(N)])
        self.assertEqual(list(map(attrgetter("x", "y"), points)), [(i, -i) for i in range(N)])

    def test_mixed_classes(self):
        items = [Point(1, 2), Other(), Slotted(3), Computed(4), Fallback(), Pair(5, 6), Point(7, 8)]
        want = [1, "class value", 3, 1004, "fallback x", 5, 7]
        for _ in range(60):
            self.assertEqual(list(map(attrgetter("x"), items)), want)
            self.assertEqual(list(map(lambda o: o.x, items)), want)

    def test_instances_laid_out_differently(self):
        plain = [Point(i, 0) for i in range(8)]
        reordered = Point.__new__(Point)
        reordered.y = "y first"
        reordered.x = "x second"
        seen = Point(1, 2)
        vars(seen)["x"] = "through vars"
        replaced = Point(1, 2)
        replaced.__dict__ = {"x": "new dict"}
        extra = Point(1, 2)
        extra.z = 5
        del extra.y
        shadow = Other()
        shadow.x = "instance value"
        missing = Point(1, 2)
        del missing.x
        items = plain + [reordered, seen, replaced, extra, shadow] + plain
        want = list(range(8)) + ["x second", "through vars", "new dict", 1, "instance value"] + list(range(8))
        for _ in range(60):
            self.assertEqual(list(map(attrgetter("x"), items)), want)
        self.assertEqual(collect(attrgetter("x"), plain + [missing] + plain), list(range(8)) + ["AttributeError"])
        self.assertEqual(collect(attrgetter("y"), [Slotted(1)]), ["AttributeError"])

    def test_class_changes_while_the_map_runs(self):
        class Shifty:
            def __init__(self, x):
                self.x = x

        items = [Shifty(i) for i in range(12)]

        def source():
            for i, item in enumerate(items):
                if i == 4:
                    Shifty.x = property(lambda self: "from property")
                if i == 8:
                    del Shifty.x
                yield item

        self.assertEqual(
            list(map(attrgetter("x"), source())),
            [0, 1, 2, 3] + ["from property"] * 4 + [8, 9, 10, 11],
        )

        def swapping():
            for i, item in enumerate(items):
                if i == 6:
                    item.__class__ = Other
                yield item

        self.assertEqual(list(map(attrgetter("x"), swapping())), list(range(12)))

    def test_dotted_names(self):
        outer = [Point(Point(i, 0), 0) for i in range(N)]
        self.assertEqual(list(map(attrgetter("x.x"), outer)), list(range(N)))


class MethodCallers(unittest.TestCase):
    def test_one_class(self):
        points = [Point(i, 0) for i in range(N)]
        self.assertEqual(list(map(methodcaller("norm"), points)), [2 * i for i in range(N)])
        self.assertEqual(list(map(methodcaller("add", 5), points)), [i + 5 for i in range(N)])
        self.assertEqual(list(map(methodcaller("add", 5, 2), points)), [i + 7 for i in range(N)])
        self.assertEqual(list(map(methodcaller("add", 1, w=4), points)), [i + 5 for i in range(N)])
        self.assertEqual(list(map(methodcaller("loop"), points)), [3 * i + 3 for i in range(N)])

    def test_mixed_receivers(self):
        shadowed = Point(9, 0)
        shadowed.norm = lambda: "instance callable"
        items = [Point(1, 0), Other(), Slotted(3), Computed(4), shadowed, Point(5, 0)]
        want = [2, "other", -3, 4, "instance callable", 10]
        for _ in range(60):
            self.assertEqual(list(map(methodcaller("norm"), items)), want)
        words = ["ab", "Cd", "eF"] * 40
        self.assertEqual(list(map(methodcaller("upper"), words)), [w.upper() for w in words])
        self.assertEqual(list(map(methodcaller("split", "b"), ["abc", "xby"])), [["a", "c"], ["x", "y"]])

    def test_errors(self):
        self.assertEqual(collect(methodcaller("norm"), [Point(1, 0), 5]), [2, "AttributeError"])
        self.assertEqual(collect(methodcaller("add"), [Point(1, 0)]), ["TypeError"])
        self.assertEqual(collect(methodcaller("add", 1, 2, 3), [Point(1, 0)]), ["TypeError"])

        class Bad:
            def norm(self):
                raise KeyError("inside")

        self.assertEqual(collect(methodcaller("norm"), [Point(1, 0), Bad(), Point(2, 0)]), [2, "KeyError"])

    def test_class_changes_while_the_map_runs(self):
        class Shifty:
            def __init__(self, x):
                self.x = x

            def norm(self):
                return self.x

        items = [Shifty(i) for i in range(12)]

        def source():
            for i, item in enumerate(items):
                if i == 4:
                    Shifty.norm = lambda self: self.x * 100
                if i == 8:
                    item.norm = lambda: "own"
                yield item

        self.assertEqual(
            list(map(methodcaller("norm"), source())),
            [0, 1, 2, 3, 400, 500, 600, 700, "own", 900, 1000, 1100],
        )

    def test_other_consumers(self):
        points = [Point((i * 7) % 11, i) for i in range(60)]
        caller = methodcaller("norm")
        for _ in range(40):
            self.assertEqual([v for v in map(caller, points)], [p.x * 2 for p in points])
            self.assertEqual(max(points, key=caller).x, 10)
            self.assertEqual(sorted(points, key=caller)[0].x, 0)
            self.assertEqual(sum(map(attrgetter("x"), points)), sum(p.x for p in points))
            self.assertEqual(min(map(itemgetter(0), [(p.x, p.y) for p in points])), 0)
            self.assertEqual([caller(p) for p in points[:5]], [p.x * 2 for p in points[:5]])
            self.assertEqual(dict(zip(map(attrgetter("y"), points), map(caller, points)))[3], points[3].x * 2)


if __name__ == "__main__":
    unittest.main()
