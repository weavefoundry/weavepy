"""Weak references' cached hashes (hash(wr), weak references as lru_cache
keys and in tuple keys) and lru_cache calls that spread a tuple or list
(f(*args)), in loops warm enough to compile."""

import functools
import gc
import unittest
import weakref

N = 2000


class Obj:
    def __init__(self, v):
        self.v = v

    def __hash__(self):
        return hash(self.v)

    def __eq__(self, other):
        return isinstance(other, Obj) and self.v == other.v


class WeakrefHashTests(unittest.TestCase):
    def test_hash_before_and_after_death(self):
        o = Obj(7)
        r = weakref.ref(o)
        for _ in range(N):
            self.assertEqual(hash(r), hash(7))
        del o
        gc.collect()
        self.assertIsNone(r())
        # The hash computed while alive stays.
        for _ in range(N):
            self.assertEqual(hash(r), hash(7))

    def test_dead_without_hash_raises(self):
        o = Obj(3)
        r = weakref.ref(o)
        del o
        gc.collect()
        for _ in range(100):
            with self.assertRaises(TypeError):
                hash(r)

    def test_unhashable_referent(self):
        class U:
            __hash__ = None
        u = U()
        r = weakref.ref(u)
        for _ in range(100):
            with self.assertRaises(TypeError):
                hash(r)

    def test_dict_and_tuple_keys(self):
        objs = [Obj(i) for i in range(5)]
        refs = [weakref.ref(o) for o in objs]
        d = {}
        for _ in range(N // 10):
            for i, r in enumerate(refs):
                d[(r, i)] = i
        self.assertEqual(len(d), 5)
        for i, r in enumerate(refs):
            self.assertEqual(d[(weakref.ref(objs[i]), i)], i)

    def test_callback_refs_are_distinct_objects(self):
        o = Obj(1)
        calls = []
        r1 = weakref.ref(o, calls.append)
        r2 = weakref.ref(o)
        self.assertIsNot(r1, r2)
        self.assertEqual(r1, r2)
        for _ in range(N):
            self.assertEqual(hash(r1), hash(r2))


class LruWeakrefKeyTests(unittest.TestCase):
    def test_weakref_key(self):
        @functools.lru_cache(maxsize=None)
        def f(r):
            return r().v * 2

        o = Obj(5)
        r = weakref.ref(o)
        for _ in range(N):
            self.assertEqual(f(r), 10)
        info = f.cache_info()
        self.assertEqual(info.misses, 1)
        self.assertEqual(info.hits, N - 1)
        # A second ref to the same referent is an equal key.
        r2 = weakref.ref(o, lambda _: None)
        self.assertEqual(f(r2), 10)
        self.assertEqual(f.cache_info().misses, 1)

    def test_two_weakref_args(self):
        @functools.lru_cache(maxsize=128)
        def g(a, b):
            return a().v + b().v

        x, y = Obj(1), Obj(2)
        rx, ry = weakref.ref(x), weakref.ref(y)
        for _ in range(N):
            self.assertEqual(g(rx, ry), 3)
            self.assertEqual(g(ry, rx), 3)
        self.assertEqual(g.cache_info().misses, 2)

    def test_dead_ref_key(self):
        @functools.lru_cache(maxsize=None)
        def h(r):
            return r() is None

        o = Obj(9)
        r = weakref.ref(o)
        self.assertFalse(h(r))
        del o
        gc.collect()
        # The same ref object: its cached hash keeps it a hit.
        for _ in range(100):
            self.assertFalse(h(r))


class LruSpreadTests(unittest.TestCase):
    def test_tuple_and_list_spread(self):
        @functools.lru_cache(maxsize=None)
        def add(a, b, c=0):
            return a + b + c

        t = (1, 2)
        lst = [3, 4]
        for _ in range(N):
            self.assertEqual(add(*t), 3)
            self.assertEqual(add(*lst), 7)
            self.assertEqual(add(*(1, 2, 3)), 6)
        info = add.cache_info()
        self.assertEqual(info.misses, 3)
        self.assertEqual(info.hits, 3 * N - 3)

    def test_spread_misses_and_eviction(self):
        @functools.lru_cache(maxsize=4)
        def sq(x):
            return x * x

        for i in range(N):
            self.assertEqual(sq(*(i % 8,)), (i % 8) ** 2)
        info = sq.cache_info()
        self.assertEqual(info.currsize, 4)
        self.assertEqual(info.hits + info.misses, N)

    def test_spread_typed(self):
        @functools.lru_cache(maxsize=None, typed=True)
        def ident(x):
            return (type(x).__name__, x)

        for _ in range(N):
            self.assertEqual(ident(*(1,)), ("int", 1))
            self.assertEqual(ident(*[1.0]), ("float", 1.0))
            self.assertEqual(ident(*(True,)), ("bool", True))
        self.assertEqual(ident.cache_info().misses, 3)

    def test_spread_with_kwargs(self):
        @functools.lru_cache(maxsize=None)
        def kw(a, b=1):
            return a * 10 + b

        for _ in range(N):
            self.assertEqual(kw(*(1,), b=2), 12)
            self.assertEqual(kw(*(1,)), 11)
        self.assertEqual(kw.cache_info().misses, 2)

    def test_spread_errors(self):
        @functools.lru_cache(maxsize=None)
        def one(x):
            return x

        for _ in range(100):
            with self.assertRaises(TypeError):
                one(*([],))
            with self.assertRaises(TypeError):
                one(*(1, 2))
        self.assertEqual(one(*("s",)), "s")

    def test_spread_exception_not_cached(self):
        calls = []

        @functools.lru_cache(maxsize=None)
        def boom(x):
            calls.append(x)
            if x < 0:
                raise ValueError(x)
            return x

        for _ in range(50):
            with self.assertRaises(ValueError):
                boom(*(-1,))
        self.assertEqual(len(calls), 50)
        self.assertEqual(boom(*(2,)), 2)


if __name__ == "__main__":
    unittest.main()
