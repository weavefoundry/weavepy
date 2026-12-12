"""Attribute stores through Python __set__, setters and __setattr__.

Compiled stores remember, per site and class version, which Python
function takes the store; replacing the descriptor, its __set__, the
setter or the hook must take effect at once, and the memo keeps nothing
alive.
"""

import gc
import unittest
import weakref

N = 3000


class Desc:
    def __init__(self, tag):
        self.tag = tag

    def __set_name__(self, owner, name):
        self.name = "_" + name

    def __get__(self, obj, typ=None):
        return getattr(obj, self.name, None)

    def __set__(self, obj, val):
        setattr(obj, self.name, (self.tag, val))


def store_loop(o, n=N):
    for i in range(n):
        o.d = i
    return o.d


class StoreAttrFunctionMemoTest(unittest.TestCase):
    def test_descriptor_replaced(self):
        class C:
            d = Desc("a")

        o = C()
        self.assertEqual(store_loop(o), ("a", N - 1))
        new = Desc("b")
        new.__set_name__(C, "d")
        C.d = new
        self.assertEqual(store_loop(o), ("b", N - 1))
        del C.d
        self.assertEqual(store_loop(o), N - 1)
        self.assertEqual(o.__dict__["d"], N - 1)

    def test_set_replaced(self):
        class D(Desc):
            pass

        class C:
            d = D("x")

        o = C()
        self.assertEqual(store_loop(o), ("x", N - 1))

        def other_set(self, obj, val):
            obj.__dict__["_d"] = ("other", val)

        D.__set__ = other_set
        self.assertEqual(store_loop(o), ("other", N - 1))

    def test_descriptor_class_swapped(self):
        class Loud(Desc):
            def __set__(self, obj, val):
                obj.__dict__["_d"] = ("loud", val)

        class C:
            d = Desc("q")

        o = C()
        self.assertEqual(store_loop(o), ("q", N - 1))
        C.__dict__["d"].__class__ = Loud
        self.assertEqual(store_loop(o), ("loud", N - 1))

    def test_property_reinitialized(self):
        def plain(self, n):
            self._d = n

        def doubled(self, n):
            self._d = 2 * n

        p = property(lambda self: self._d, plain)

        class K:
            d = p

        o = K()
        self.assertEqual(store_loop(o), N - 1)
        p.__init__(lambda self: self._d, doubled)
        self.assertEqual(store_loop(o), 2 * (N - 1))

    def test_property_and_hook(self):
        class P:
            def __init__(self):
                self.log = []

            @property
            def d(self):
                return self.log[-1]

            @d.setter
            def d(self, v):
                self.log.append(v)

        p = P()
        self.assertEqual(store_loop(p), N - 1)
        self.assertEqual(len(p.log), N)

        def hook(self, name, value):
            object.__setattr__(self, "seen", (name, value))

        class H:
            pass

        h = H()
        store_loop(h)
        self.assertEqual(h.d, N - 1)
        H.__setattr__ = hook
        store_loop(h, 10)
        self.assertEqual(h.seen, ("d", 9))
        self.assertEqual(h.d, N - 1)

    def test_classes_share_a_site(self):
        class A:
            d = Desc("A")

        class B:
            d = Desc("B")

        a, b = A(), B()
        for _ in range(3):
            self.assertEqual(store_loop(a, 300), ("A", 299))
            self.assertEqual(store_loop(b, 300), ("B", 299))

    def test_nothing_kept_alive(self):
        class C:
            d = Desc("gone")

        store_loop(C())
        alive = weakref.ref(C)
        desc = weakref.ref(C.__dict__["d"])
        del C
        gc.collect()
        self.assertIsNone(alive())
        self.assertIsNone(desc())


if __name__ == "__main__":
    unittest.main()
