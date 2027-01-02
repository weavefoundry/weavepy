"""functools.lru_cache under classmethod and staticmethod, called on the
class, on a subclass, on an instance, and through self, in loops long
enough to compile; and objects that staticmethod holds."""

import functools
import unittest
from abc import ABC


class K:
    made = 0

    @classmethod
    @functools.lru_cache(maxsize=8)
    def parse(cls, s, *more, k=0):
        K.made += 1
        return cls.__name__, s, more, k

    @staticmethod
    @functools.lru_cache(maxsize=None)
    def fixed(s, k=0):
        K.made += 1
        return [s, k]

    def of_self(self, s):
        return self.parse(s), self.fixed(s)


class Sub(K):
    pass


class Based(ABC):
    @classmethod
    @functools.lru_cache
    def parse(cls, s):
        return cls.__name__, s


class Calls:
    def __init__(self, tag):
        self.tag = tag

    def __call__(self, *args):
        return (self.tag,) + args

    def __get__(self, obj, cls):
        raise AssertionError("bound")


class Holder:
    held = staticmethod(Calls("held"))
    part = staticmethod(functools.partial(max, 5))
    made = staticmethod(int)
    over = classmethod(functools.partial(lambda *a: a, 1))


class CachedMethodsTest(unittest.TestCase):
    def test_on_the_class(self):
        K.parse.cache_clear()
        K.made = 0
        for i in range(600):
            self.assertEqual(K.parse("a"), ("K", "a", (), 0))
            self.assertEqual(Sub.parse("a"), ("Sub", "a", (), 0))
            self.assertIs(K.parse("b"), K.parse("b"))
            self.assertIs(K.fixed("b"), K.fixed("b"))
            self.assertIs(Sub.fixed("b"), K.fixed("b"))
        self.assertEqual(K.made, 4)
        self.assertEqual(K.parse.cache_info().currsize, 3)

    def test_on_an_instance(self):
        k, s = K(), Sub()
        for i in range(600):
            self.assertEqual(k.parse("a"), ("K", "a", (), 0))
            self.assertEqual(s.parse("a"), ("Sub", "a", (), 0))
            self.assertIs(k.fixed("c"), s.fixed("c"))
            self.assertEqual(k.of_self("d"),
                             (("K", "d", (), 0), ["d", 0]))
            self.assertEqual(s.of_self("d"),
                             (("Sub", "d", (), 0), ["d", 0]))

    def test_misses_and_keywords(self):
        k = K()
        for i in range(600):
            self.assertEqual(K.parse(i), ("K", i, (), 0))
            self.assertEqual(k.parse(i, 1, k=2), ("K", i, (1,), 2))
            self.assertEqual(K.parse(*(i, 3), **{"k": 4}), ("K", i, (3,), 4))
            self.assertEqual(k.fixed(i, k=1), [i, 1])

    def test_shadowed(self):
        def call(x):
            return x.parse("a")

        k, other = K(), K()
        other.__dict__["parse"] = lambda s: "own"
        for i in range(600):
            self.assertEqual(call(k), ("K", "a", (), 0))
            self.assertEqual(call(K), ("K", "a", (), 0))
            if i % 3 == 0:
                self.assertEqual(call(other), "own")

    def test_replaced(self):
        class C:
            @classmethod
            @functools.lru_cache
            def f(cls):
                return 1

            @staticmethod
            @functools.lru_cache
            def g():
                return 2

        c = C()

        def both():
            return C.f(), c.f(), C.g(), c.g()

        for i in range(600):
            self.assertEqual(both(), (1, 1, 2, 2))
        C.f = classmethod(functools.lru_cache(lambda cls: cls))
        C.g = staticmethod(functools.lru_cache(lambda: 4))
        for i in range(600):
            self.assertEqual(both(), (C, C, 4, 4))
        C.f = staticmethod(functools.lru_cache(lambda: 5))
        C.g = lambda *a: len(a)
        for i in range(600):
            self.assertEqual(both(), (5, 5, 0, 1))

    def test_metaclass(self):
        b = Based()
        for i in range(600):
            self.assertEqual(Based.parse("a"), ("Based", "a"))
            self.assertEqual(b.parse("a"), ("Based", "a"))

    def test_objects(self):
        h = Holder()
        for i in range(600):
            self.assertEqual(Holder.held(i), ("held", i))
            self.assertEqual(h.held(i), ("held", i))
            self.assertEqual(Holder.part(i), max(5, i))
            self.assertEqual(h.part(i), max(5, i))
            self.assertEqual((Holder.made("7"), h.made("7")), (7, 7))
            self.assertEqual(Holder.over(2), (1, Holder, 2))
            self.assertEqual(h.over(2), (1, Holder, 2))
            held = h.held
            self.assertIs(held, Holder.held)
            self.assertEqual(held.tag, "held")

    def test_errors(self):
        k = K()
        for i in range(300):
            with self.assertRaises(TypeError):
                K.parse()
            with self.assertRaises(TypeError):
                K.parse([])
            with self.assertRaises(TypeError):
                k.fixed()
            with self.assertRaises(TypeError):
                k.fixed({})


if __name__ == "__main__":
    unittest.main()
