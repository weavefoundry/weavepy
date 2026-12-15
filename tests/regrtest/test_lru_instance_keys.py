"""`functools.lru_cache` hits keyed on instances with Python hashes.

A call of a wrapper whose key holds an instance whose class's `__hash__`
and `__eq__` evaluate without a frame is settled natively, in a bounded
cache too (which keeps its recency in its dictionary's order once a key
of that kind arrives), and a property whose getter is a wrapper reads the
cached value. These tests check results, statistics, recency and
eviction against the general path's.
"""

import functools
import ipaddress
import unittest

N = 3000


class Key:
    __slots__ = ("v",)

    def __init__(self, v):
        self.v = v

    def __eq__(self, o):
        return isinstance(o, Key) and self.v == o.v

    def __hash__(self):
        return hash(hex(int(self.v)))


class LruInstanceKeyTests(unittest.TestCase):
    def test_bounded_hits_and_info(self):
        calls = []

        @functools.lru_cache(maxsize=4)
        def f(k):
            calls.append(k.v)
            return k.v * 10

        a, b = Key(1), Key(2)
        for _ in range(N):
            self.assertEqual(f(a), 10)
            self.assertEqual(f(b), 20)
        self.assertEqual(f(Key(1)), 10)
        self.assertEqual(calls, [1, 2])
        info = f.cache_info()
        self.assertEqual((info.hits, info.misses, info.currsize), (2 * N - 1, 2, 2))

    def test_recency_and_eviction(self):
        calls = []

        @functools.lru_cache(maxsize=3)
        def f(k):
            calls.append(k.v)
            return k.v

        keys = [Key(i) for i in range(4)]
        for k in keys[:3]:
            f(k)
        for _ in range(N):
            f(keys[0])
            f(keys[2])
        # keys[1] is the least recently used: the fourth key evicts it.
        f(keys[3])
        del calls[:]
        f(keys[0])
        f(keys[2])
        f(keys[3])
        self.assertEqual(calls, [])
        f(keys[1])
        self.assertEqual(calls, [1])

    def test_mixed_keys(self):
        @functools.lru_cache(maxsize=8)
        def f(*args):
            return args

        k = Key(5)
        for _ in range(N):
            self.assertEqual(f(k), (k,))
            self.assertEqual(f(1), (1,))
            self.assertEqual(f("a", k), ("a", k))
        self.assertEqual(f.cache_info().misses, 3)
        self.assertEqual(f.cache_info().currsize, 3)

    def test_unbounded_and_typed(self):
        @functools.lru_cache(maxsize=None)
        def g(k):
            return k.v

        @functools.lru_cache(maxsize=4, typed=True)
        def t(k):
            return k.v

        k = Key(3)
        for _ in range(N):
            self.assertEqual(g(k), 3)
            self.assertEqual(t(k), 3)
        self.assertEqual(g.cache_info().misses, 1)
        self.assertEqual(t.cache_info().misses, 1)

    def test_equal_but_distinct_and_changed_hash(self):
        @functools.lru_cache(maxsize=4)
        def f(k):
            return id(k)

        a = Key(7)
        first = f(a)
        for _ in range(N):
            self.assertEqual(f(Key(7)), first)
        a.v = 8
        # The stored key's hash was taken when it was stored.
        self.assertNotEqual(f(Key(8)), first)

    def test_eq_and_hash_errors(self):
        class Bad:
            def __init__(self, raise_hash):
                self.raise_hash = raise_hash

            def __hash__(self):
                if self.raise_hash:
                    raise ValueError("hash")
                return 1

            def __eq__(self, o):
                raise KeyError("eq")

        @functools.lru_cache(maxsize=4)
        def f(k):
            return 1

        ok = Bad(False)
        for _ in range(N):
            f(ok)
        with self.assertRaises(ValueError):
            f(Bad(True))
        with self.assertRaises(KeyError):
            f(Bad(False))

    def test_cache_clear(self):
        @functools.lru_cache(maxsize=4)
        def f(k):
            return k.v

        k = Key(1)
        for _ in range(N):
            f(k)
        f.cache_clear()
        self.assertEqual(f.cache_info().currsize, 0)
        self.assertEqual(f(k), 1)
        self.assertEqual(f.cache_info().misses, 1)

    def test_property_over_wrapper(self):
        class Host:
            __slots__ = ("v", "__weakref__")

            def __init__(self, v):
                self.v = v

            def __eq__(self, o):
                return isinstance(o, Host) and self.v == o.v

            def __hash__(self):
                return hash(self.v)

            @property
            @functools.lru_cache()
            def doubled(self):
                return [self.v * 2]

        h = Host(4)
        first = h.doubled
        for _ in range(N):
            self.assertIs(h.doubled, first)
        self.assertIs(Host(4).doubled, first)
        self.assertEqual(Host(5).doubled, [10])
        info = type(h).doubled.fget.cache_info()
        self.assertEqual(info.misses, 2)

    def test_property_site_over_other_classes(self):
        class Cached:
            __slots__ = ("v", "__weakref__")

            def __init__(self, v):
                self.v = v

            def __eq__(self, o):
                return isinstance(o, Cached) and self.v == o.v

            def __hash__(self):
                return hash(self.v)

            @property
            @functools.lru_cache(maxsize=8)
            def p(self):
                return ("cached", self.v)

        class Plain:
            @property
            def p(self):
                return "plain"

        class Field:
            def __init__(self):
                self.p = "field"

        def read(o):
            return o.p

        objs = [Cached(1), Plain(), Field(), Cached(2)]
        for _ in range(N // 4):
            self.assertEqual(
                [read(o) for o in objs],
                [("cached", 1), "plain", "field", ("cached", 2)],
            )
        Cached.p = property(lambda self: "replaced")
        self.assertEqual(read(objs[0]), "replaced")

    def test_ipaddress_properties(self):
        addrs = [ipaddress.ip_address(a) for a in ("192.168.1.1", "8.8.8.8", "::1")]
        expect = [(a.is_private, a.is_global) for a in addrs]
        for _ in range(N // 10):
            for a, e in zip(addrs, expect):
                self.assertEqual((a.is_private, a.is_global), e)
        self.assertEqual(expect[0], (True, False))
        self.assertEqual(expect[1], (False, True))


if __name__ == "__main__":
    unittest.main()
