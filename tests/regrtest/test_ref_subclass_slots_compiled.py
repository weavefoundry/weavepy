"""__slots__ of weakref.ref subclasses (WeakMethod, KeyedRef, a user
class) read, called, stored and deleted from compiled loops: values and
calls as stored, an unset slot's AttributeError, the reference still
working (its referent, its callback, its hash), a WeakMethod whose
object or function died, and a subclass without __slots__, each
matching CPython."""

import gc
import unittest
import weakref


class O:
    def m(self):
        return "m"


class R(weakref.ref):
    __slots__ = ("f", "g")

    def __new__(cls, ob, f):
        self = weakref.ref.__new__(cls, ob)
        self.f = f
        return self

    def __init__(self, ob, f):
        super().__init__(ob)


class D(weakref.ref):
    pass


class RefSubclassSlotTests(unittest.TestCase):
    def test_reads_calls_stores(self):
        o = O()
        r = R(o, len)

        def loop(n):
            out = None
            for i in range(n):
                r.g = i
                out = (r.f("abc"), r.f, r.g, r())
            return out

        for n in (1, 300):
            self.assertEqual(loop(n), (3, len, n - 1, o))
        del r.g
        with self.assertRaises(AttributeError):
            for i in range(300):
                r.g
        self.assertEqual(hash(r), hash(o))

    def test_weakmethod(self):
        o = O()
        wm = weakref.WeakMethod(o.m)

        def calls(n):
            out = None
            for i in range(n):
                out = wm()
            return out

        for n in (1, 300):
            bm = calls(n)
            self.assertEqual(bm(), "m")
            self.assertIs(bm.__self__, o)
        del o, bm
        gc.collect()
        self.assertIsNone(calls(300))

    def test_keyedref(self):
        o = O()
        seen = []
        k = weakref.KeyedRef(o, lambda r: seen.append(r.key), "the-key")

        def keys(n):
            out = None
            for i in range(n):
                out = k.key
            return out

        self.assertEqual(keys(300), "the-key")
        del o
        gc.collect()
        self.assertEqual(seen, ["the-key"])

    def test_dict_subclass(self):
        o = O()
        d = D(o)
        d.extra = 5

        def reads(n):
            out = None
            for i in range(n):
                out = (d.extra, d())
            return out

        self.assertEqual(reads(300), (5, o))


if __name__ == "__main__":
    unittest.main()
