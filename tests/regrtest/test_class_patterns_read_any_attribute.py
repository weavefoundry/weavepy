"""Class patterns over slots, slotted dataclasses, named tuples, properties,
methods, class data, and names that are missing, in compiled loops."""
import dataclasses
import typing
import unittest


class Slots:
    __slots__ = ("x", "y")
    __match_args__ = ("x", "y")

    def __init__(self, x, y):
        self.x = x
        self.y = y


@dataclasses.dataclass(slots=True)
class Point:
    x: int
    y: int = 7


@dataclasses.dataclass(frozen=True, slots=True)
class Line:
    a: Point
    b: Point


class Pair(typing.NamedTuple):
    left: int
    right: int


class Props:
    kind = "props"

    def __init__(self, v):
        self._v = v

    @property
    def v(self):
        return self._v

    @property
    def broken(self):
        raise AttributeError("broken")

    @property
    def angry(self):
        if self._v == 4:
            raise ZeroDivisionError("angry")
        return None

    def method(self):
        return self._v


class Hook:
    calls = 0

    def __getattr__(self, name):
        Hook.calls += 1
        if name == "made":
            return "up"
        raise AttributeError(name)


class Access:
    def __init__(self):
        self.x = 1

    def __getattribute__(self, name):
        if name == "x":
            return "seen"
        return object.__getattribute__(self, name)


class SubPoint(Point):
    pass


def slots(v):
    match v:
        case Slots(0, y):
            return "zero", y
        case Slots(x=x, y=2):
            return "two", x
        case Slots(x, y):
            return x, y
        case Slots():
            return "unset"
    return None


def points(v):
    match v:
        case Line(Point(0, 0), Point(x, y)):
            return "from origin", x, y
        case Line(a=Point(x=x), b=Point(x=z)) if x == z:
            return "upright", x
        case Line(a, b):
            return a, b
        case SubPoint(x, y):
            return "sub", x, y
        case Point(x, y):
            return x, y
    return None


def pairs(v):
    match v:
        case Pair(1, r):
            return "one", r
        case Pair(left=x, right=y):
            return x, y
        case (a, b):
            return "plain", a, b
    return None


def props(v):
    match v:
        case Props(v=0):
            return "zero"
        case Props(v=1, kind=k):
            return k
        case Props(v=2, method=m):
            return m()
        case Props(v=3, nothing=_):
            return "never"
        case Props(v=3, broken=_):
            return "never"
        case Props(v=4, angry=_):
            return "never"
        case Props(v=v):
            return "other", v
    return None


def hooks(v):
    match v:
        case Hook(made=m, absent=_):
            return "never", m
        case Hook(made=m):
            return m
    return None


def access(v):
    match v:
        case Access(x=x):
            return x
    return None


class ClassPatterns(unittest.TestCase):
    N = 3000

    def many(self, f, subject, expected):
        def run(n):
            for _ in range(n):
                got = f(subject)
            return got

        for _ in range(2):
            self.assertEqual(run(self.N), expected)

    def test_slots(self):
        self.many(slots, Slots(0, 5), ("zero", 5))
        self.many(slots, Slots(3, 2), ("two", 3))
        self.many(slots, Slots([3], 4), ([3], 4))
        bare = Slots.__new__(Slots)
        self.many(slots, bare, "unset")
        bare.x = 0
        self.many(slots, bare, "unset")
        self.many(slots, 5, None)

    def test_slotted_dataclasses(self):
        o = Point(0, 0)
        self.many(points, o, (0, 0))
        self.many(points, Point(3), (3, 7))
        self.many(points, SubPoint(3, 4), ("sub", 3, 4))
        self.many(points, Line(o, Point(3, 4)), ("from origin", 3, 4))
        self.many(points, Line(Point(5, 1), Point(5, 2)), ("upright", 5))
        a, b = Point(1, 1), Point(2, 2)
        self.many(points, Line(a, b), (a, b))

    def test_named_tuples(self):
        self.many(pairs, Pair(1, 2), ("one", 2))
        self.many(pairs, Pair(2, 3), (2, 3))
        self.many(pairs, (2, 3), ("plain", 2, 3))

    def test_properties_and_methods(self):
        self.many(props, Props(0), "zero")
        self.many(props, Props(1), "props")
        self.many(props, Props(2), 2)
        self.many(props, Props(3), ("other", 3))
        self.many(props, Props("s"), ("other", "s"))
        with self.assertRaisesRegex(ZeroDivisionError, "angry"):
            self.many(props, Props(4), None)

    def test_getattr_hooks(self):
        before = Hook.calls
        self.many(hooks, Hook(), "up")
        self.assertEqual(Hook.calls - before, 3 * 2 * self.N)
        self.many(access, Access(), "seen")

    def test_class_changes(self):
        class Late:
            def __init__(self):
                self.x = 1

        def f(v):
            match v:
                case Late(y=y):
                    return "y", y
                case Late(x=x):
                    return "x", x

        v = Late()
        self.many(f, v, ("x", 1))
        Late.y = 5
        self.many(f, v, ("y", 5))
        Late.y = property(lambda self: self.x + 1)
        self.many(f, v, ("y", 2))
        del Late.y
        self.many(f, v, ("x", 1))
        v.y = 9
        self.many(f, v, ("y", 9))
        Late.x = property(lambda self: "shadowed")
        del v.y
        self.many(f, v, ("x", "shadowed"))

    def test_errors(self):
        def twice(v):
            match v:
                case Slots(1, x=2):
                    return 1

        def surplus(v):
            match v:
                case Pair(1, 2, 3):
                    return 1

        def not_a_class(v, cls):
            match v:
                case cls():
                    return 1

        s = Slots(1, 2)
        with self.assertRaisesRegex(TypeError, "multiple sub-patterns"):
            self.many(twice, s, None)
        with self.assertRaisesRegex(TypeError, "accepts 2 positional"):
            self.many(surplus, Pair(1, 2), None)
        with self.assertRaisesRegex(TypeError, "must be a class"):
            not_a_class(1, 5)

    def test_many_names(self):
        @dataclasses.dataclass(slots=True)
        class Wide:
            a: int
            b: int
            c: int
            d: int
            e: int

        def f(v):
            match v:
                case Wide(1, 2, 3, 4, e):
                    return e
                case Wide(a, b, c, d, e=6):
                    return a, b, c, d

        self.many(f, Wide(1, 2, 3, 4, 5), 5)
        self.many(f, Wide(9, 2, 3, 4, 6), (9, 2, 3, 4))
        self.many(f, Wide(9, 2, 3, 4, 7), None)

    def test_builtins(self):
        def f(v):
            match v:
                case bool(b):
                    return "bool", b
                case int(real=r) if r > 5:
                    return "big", r
                case int(n):
                    return "int", n
                case str(s) | bytes(s):
                    return s
                case dict(d):
                    return len(d)

        class Int(int):
            pass

        self.many(f, True, ("bool", True))
        self.many(f, 9, ("big", 9))
        self.many(f, 3, ("int", 3))
        self.many(f, Int(3), ("int", 3))
        self.many(f, b"b", b"b")
        self.many(f, {"a": 1}, 1)
        self.many(f, None, None)


if __name__ == "__main__":
    unittest.main()
