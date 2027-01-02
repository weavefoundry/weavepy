"""Calls of what a class holds that binds to nothing: what static methods
wrap, bound methods, classes, built-in functions, and partials."""

import functools
import gc
import unittest
import weakref


class Point:
    def __init__(self, x=0):
        self.x = x


class Scale:
    def __init__(self, by):
        self.by = by

    def times(self, x):
        return self.by * x

    def __call__(self, x):
        return self.by + x


def add(x, y=1):
    return x + y


class Meta(type):
    def made(cls):
        return "made"


class WithMeta(metaclass=Meta):
    pass


class Tools:
    make = staticmethod(Point)
    meta = staticmethod(WithMeta)
    plain = Point
    twice = staticmethod(Scale(2).times)
    thrice = Scale(3).times
    plus = staticmethod(functools.partial(add, y=10))
    hexes = staticmethod(functools.partial(int, base=16))
    size = staticmethod(len)
    length = len
    scaled = staticmethod(Scale(5))
    mapping = dict
    cached = staticmethod(functools.lru_cache(add))
    partial = functools.partial(add, 7)


class Sub(Tools):
    pass


def through_class(cls):
    return (type(cls.make()), cls.make(3).x, type(cls.meta()),
            cls.plain(4).x, cls.twice(4), cls.thrice(4), cls.plus(1),
            cls.hexes("ff"), cls.size("abc"), cls.length([1]),
            cls.scaled(1), cls.mapping(a=1), cls.cached(2),
            cls.partial())


def through_instance(obj):
    return (type(obj.make()), obj.make(3).x, type(obj.meta()),
            obj.plain(4).x, obj.twice(4), obj.thrice(4), obj.plus(1),
            obj.hexes("ff"), obj.size("abc"), obj.length([1]),
            obj.scaled(1), obj.mapping(a=1), obj.cached(2))


WANT = (Point, 3, WithMeta, 4, 8, 12, 11, 255, 3, 1, 6, {"a": 1}, 3)


class ClassValueTests(unittest.TestCase):
    def test_reads(self):
        for _ in range(1500):
            self.assertEqual(through_class(Tools), WANT + (8,))
            self.assertEqual(through_class(Sub), WANT + (8,))
            self.assertEqual(through_instance(Tools()), WANT)
            self.assertEqual(through_instance(Sub()), WANT)

    def test_replaced(self):
        class Box:
            f = staticmethod(Point)

        def call(cls):
            return cls.f(1)

        def call_on(obj):
            return obj.f(1)

        box = Box()
        for _ in range(600):
            self.assertIs(type(call(Box)), Point)
            self.assertIs(type(call_on(box)), Point)
        for value, want in ((staticmethod(functools.partial(add, 2)), 3),
                            (staticmethod(Scale(9)), 10),
                            (staticmethod(Scale(9).times), 9),
                            (Scale(8).times, 8),
                            (staticmethod(add), 2),
                            (staticmethod(str), "1")):
            Box.f = value
            for _ in range(300):
                self.assertEqual(call(Box), want)
                self.assertEqual(call_on(box), want)
        Box.f = lambda *args: len(args)
        for _ in range(300):
            self.assertEqual(call(Box), 1)
            self.assertEqual(call_on(box), 2)
        box.f = lambda x: "own"
        for _ in range(300):
            self.assertEqual(call_on(box), "own")
            self.assertEqual(call(Box), 1)
        del Box.f
        with self.assertRaises(AttributeError):
            call(Box)

    def test_shadowed_by_the_metaclass(self):
        class Loud(type):
            @property
            def f(cls):
                return lambda x: "meta"

        class Quiet:
            f = staticmethod(Point)

        class Named(metaclass=Loud):
            f = staticmethod(Point)

        def call(cls):
            return cls.f(1)

        for _ in range(600):
            self.assertIs(type(call(Quiet)), Point)
            self.assertEqual(call(Named), "meta")

    def test_metaclass_changes(self):
        class Loose(type):
            pass

        class Box(metaclass=Loose):
            f = staticmethod(functools.partial(add, 1))

        def call(cls):
            return cls.f()

        for _ in range(600):
            self.assertEqual(call(Box), 2)
        Loose.f = property(lambda cls: lambda: "meta")
        for _ in range(600):
            self.assertEqual(call(Box), "meta")
        del Loose.f
        for _ in range(600):
            self.assertEqual(call(Box), 2)

    def test_wrapped_values_go(self):
        class Box:
            pass

        def call(cls):
            return cls.f(1)

        gone = []
        for k in range(300):
            scale = Scale(k)
            gone.append(weakref.ref(scale))
            Box.f = staticmethod(scale)
            del scale
            self.assertEqual(call(Box), k + 1)
        del Box.f
        gc.collect()
        self.assertEqual([r for r in gone if r() is not None], [])


class BoundKeywordTests(unittest.TestCase):
    def test_bound_methods_by_name(self):
        class Shape:
            def area(self, w=1, h=1, *, scale=1):
                return w * h * scale

            @classmethod
            def named(cls, name="x", size=0):
                return cls.__name__, name, size

            def __call__(self, a, b=2, **rest):
                return a, b, rest

        area = Shape().area
        named = Shape.named
        shape = Shape()
        for _ in range(1500):
            self.assertEqual(area(w=2, h=3), 6)
            self.assertEqual(area(2, h=3), 6)
            self.assertEqual(area(h=3, w=2, scale=2), 12)
            self.assertEqual(named(size=4), ("Shape", "x", 4))
            self.assertEqual(named("n", size=4), ("Shape", "n", 4))
            self.assertEqual(shape(1, b=3), (1, 3, {}))
            self.assertEqual(shape(1, c=3), (1, 2, {"c": 3}))
        with self.assertRaises(TypeError):
            area(w=1, width=2)
        with self.assertRaises(TypeError):
            area(1, w=2)
        with self.assertRaises(TypeError):
            shape(b=3)

    def test_cached_without_arguments(self):
        calls = []

        @functools.lru_cache
        def settings():
            calls.append(1)
            return {"debug": True}

        @functools.cache
        def default(a=1):
            calls.append(a)
            return [a]

        @functools.lru_cache(typed=True)
        def typed():
            calls.append("t")
            return len(calls)

        def both():
            return settings(), default(), default(1), typed()

        first = both()
        for _ in range(2000):
            again = both()
            for a, b in zip(first, again):
                self.assertIs(a, b)
        self.assertEqual(calls, [1, 1, 1, "t"])
        self.assertIsNot(first[1], first[2])
        self.assertEqual(settings.cache_info()[:2], (2000, 1))
        settings.cache_clear()
        self.assertIsNot(both()[0], first[0])
        self.assertEqual(settings.cache_info()[:2], (0, 1))


if __name__ == "__main__":
    unittest.main()
