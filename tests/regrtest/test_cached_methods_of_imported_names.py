"""Calls of functools.lru_cache methods through imported names, which the
compiler loads as plain attributes: the callee is a bound method."""

import functools
import gc
import sys
import types
import unittest
import weakref

ROUNDS = 400

_source = '''
import functools

log = []

class C:
    def __init__(self, k=0):
        self.k = k

    @classmethod
    @functools.lru_cache(maxsize=8)
    def made(cls, x=1, *, y=2):
        log.append((cls.__name__, x, y))
        return [cls, x, y]

    @staticmethod
    @functools.lru_cache(maxsize=None)
    def still(x=1, *, y=2):
        log.append(("still", x, y))
        return [x, y]

    @functools.cache
    def method(self, x=1, *, y=2):
        log.append(("method", self.k, x, y))
        return [self.k, x, y]

    part = functools.partial(lambda a, x: (a, x), 7)

class D(C):
    pass

inst = C(5)
'''

_mod = types.ModuleType("_cached_methods_source")
exec(_source, _mod.__dict__)
sys.modules[_mod.__name__] = _mod

from _cached_methods_source import C, D, inst, log


class ImportedNames(unittest.TestCase):
    def setUp(self):
        for c in (C.made, C.still, C.method):
            c.cache_clear()
        log.clear()

    def test_positional(self):
        for _ in range(ROUNDS):
            self.assertEqual(C.made(1), [C, 1, 2])
            self.assertEqual(D.made(1), [D, 1, 2])
            self.assertEqual(C.still(1), [1, 2])
            self.assertEqual(C.method(inst, 1), [5, 1, 2])
            self.assertEqual(inst.method(1), [5, 1, 2])
            self.assertEqual(inst.made(1), [C, 1, 2])
            self.assertEqual(inst.still(1), [1, 2])
            self.assertEqual(C.part(1), (7, 1))
        self.assertEqual(
            log,
            [("C", 1, 2), ("D", 1, 2), ("still", 1, 2), ("method", 5, 1, 2)],
        )
        self.assertIs(C.made(1), inst.made(1))
        self.assertEqual(C.made.cache_info().misses, 2)
        self.assertEqual(C.made.cache_info().hits, 3 * ROUNDS)
        self.assertEqual(C.method.cache_info()[:2], (2 * ROUNDS - 1, 1))

    def test_no_arguments(self):
        for _ in range(ROUNDS):
            self.assertEqual(C.made(), [C, 1, 2])
            self.assertEqual(inst.method(), [5, 1, 2])
            self.assertEqual(C.still(), [1, 2])
        self.assertEqual(len(log), 3)

    def test_keywords(self):
        for _ in range(ROUNDS):
            self.assertEqual(C.made(1, y=3), [C, 1, 3])
            self.assertEqual(C.made(x=1, y=3), [C, 1, 3])
            self.assertEqual(inst.method(y=4), [5, 1, 4])
            self.assertEqual(C.still(y=4), [1, 4])
        self.assertEqual(len(log), 4)
        self.assertEqual(C.made.cache_info()[:2], (2 * ROUNDS - 2, 2))

    def test_stars(self):
        one, kw, listed = (1,), {"y": 3}, [1]
        for _ in range(ROUNDS):
            self.assertEqual(C.made(*one), [C, 1, 2])
            self.assertEqual(C.made(*listed), [C, 1, 2])
            self.assertEqual(C.made(*one, **kw), [C, 1, 3])
            self.assertEqual(inst.method(*one), [5, 1, 2])
            self.assertEqual(inst.method(*one, **{}), [5, 1, 2])
            self.assertEqual(C.still(*one), [1, 2])
        self.assertEqual(len(log), 4)

    def test_evicted(self):
        for i in range(ROUNDS):
            self.assertEqual(C.made(i % 20), [C, i % 20, 2])
        self.assertEqual(C.made.cache_info()[:2], (0, ROUNDS))
        self.assertEqual(len(log), ROUNDS)

    def test_kept_bound_methods(self):
        made, method = C.made, inst.method
        for _ in range(ROUNDS):
            self.assertEqual(made(1), [C, 1, 2])
            self.assertEqual(method(1), [5, 1, 2])
            self.assertEqual(made(y=3), [C, 1, 3])
            self.assertEqual(made(*(1,)), [C, 1, 2])
        self.assertIs(made.__self__, C)
        self.assertIs(method.__self__, inst)
        r = weakref.ref(method)
        self.assertEqual(r()(1), [5, 1, 2])
        del method
        gc.collect()
        self.assertIsNone(r())

    def test_replaced(self):
        def call():
            return C.made(1)

        def read():
            f = C.method
            return f(inst, 1)

        made, method = C.__dict__["made"], C.__dict__["method"]
        for _ in range(ROUNDS):
            self.assertEqual(call(), [C, 1, 2])
            self.assertEqual(read(), [5, 1, 2])
        try:
            C.made = classmethod(lambda cls, x: ("new", cls, x))
            C.method = lambda self, x: ("new", self.k, x)
            for _ in range(ROUNDS):
                self.assertEqual(call(), ("new", C, 1))
                self.assertEqual(read(), ("new", 5, 1))
            C.made = staticmethod(functools.cache(lambda x: ("static", x)))
            for _ in range(ROUNDS):
                self.assertEqual(call(), ("static", 1))
        finally:
            C.made, C.method = made, method
        for _ in range(ROUNDS):
            self.assertEqual(call(), [C, 1, 2])
            self.assertEqual(read(), [5, 1, 2])

    def test_replaced_wrapper_dies(self):
        from _cached_methods_source import C as E

        class Big:
            pass

        big = Big()
        r = weakref.ref(big)
        E.extra = functools.cache(lambda x, big=big: x)
        del big

        def read():
            return E.extra(1)

        for _ in range(ROUNDS):
            self.assertEqual(read(), 1)
        del E.extra
        gc.collect()
        self.assertIsNone(r())
        self.assertRaises(AttributeError, read)

    def test_reads(self):
        def through_class():
            f = C.still
            return f

        def through_instance(o):
            f = o.method
            return f

        def made():
            f = C.made
            return f

        static = C.__dict__["still"].__func__
        for _ in range(ROUNDS * 5):
            self.assertIs(through_class(), static)
            self.assertIs(type(through_instance(inst)), types.MethodType)
            self.assertIs(through_instance(inst).__func__,
                          C.__dict__["method"])
            self.assertIs(through_instance(inst).__self__, inst)
            self.assertIs(made().__self__, C)

    def test_errors(self):
        for _ in range(ROUNDS):
            with self.assertRaises(TypeError):
                C.made([])
            with self.assertRaises(TypeError):
                C.made(1, 2, 3)
            with self.assertRaises(TypeError):
                inst.method(1, z=3)


if __name__ == "__main__":
    unittest.main()
