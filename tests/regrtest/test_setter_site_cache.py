"""A `STORE_ATTR` site that stores through a property's Python setter
remembers that setter under the receiver's class version: replacing the
property, re-initializing it with another setter, a class or base that
gains `__setattr__`, a receiver of another class, and a setter removed
all take the new behavior, for a local receiver and a global one."""

import unittest


class C:
    def __init__(self):
        self._v = 0

    @property
    def v(self):
        return self._v

    @v.setter
    def v(self, n):
        self._v = n


class S:
    __slots__ = ("_v",)

    def __init__(self):
        self._v = 0

    @property
    def v(self):
        return self._v

    @v.setter
    def v(self, n):
        self._v = n


def store_local(o, n):
    for i in range(n):
        o.v = i
    return o


g = None


def store_global(n):
    for i in range(n):
        g.v = i


N = 3000


class SetterSiteCacheTests(unittest.TestCase):
    def test_local_and_global_receivers(self):
        global g
        self.assertEqual(store_local(C(), N)._v, N - 1)
        self.assertEqual(store_local(S(), N)._v, N - 1)
        g = C()
        store_global(N)
        self.assertEqual(g._v, N - 1)

    def test_property_replaced(self):
        class K(C):
            pass

        o = store_local(K(), N)
        self.assertEqual(o._v, N - 1)

        def doubled(self, n):
            self._v = 2 * n

        K.v = property(C.v.fget, doubled)
        store_local(o, N)
        self.assertEqual(o._v, 2 * (N - 1))

    def test_base_property_replaced(self):
        class B:
            @property
            def v(self):
                return self._v

            @v.setter
            def v(self, n):
                self._v = n

        class K(B):
            pass

        o = store_local(K(), N)
        self.assertEqual(o._v, N - 1)

        def neg(self, n):
            self._v = -n

        B.v = property(B.v.fget, neg)
        store_local(o, N)
        self.assertEqual(o._v, -(N - 1))

    def test_property_reinitialized(self):
        def plain(self, n):
            self._v = n

        def tripled(self, n):
            self._v = 3 * n

        p = property(lambda self: self._v, plain)

        class K:
            v = p

        o = store_local(K(), N)
        self.assertEqual(o._v, N - 1)
        p.__init__(lambda self: self._v, tripled)
        store_local(o, N)
        self.assertEqual(o._v, 3 * (N - 1))

    def test_class_gains_setattr(self):
        class K(C):
            pass

        o = store_local(K(), N)
        seen = []

        def setattr_(self, name, value):
            seen.append(name)
            object.__setattr__(self, name, value)

        K.__setattr__ = setattr_
        store_local(o, 5)
        self.assertEqual(o._v, 4)
        self.assertEqual(seen.count("v"), 5)

    def test_setter_removed(self):
        class K(C):
            pass

        o = store_local(K(), N)
        K.v = property(C.v.fget)
        with self.assertRaises(AttributeError):
            store_local(o, 1)
        self.assertEqual(o._v, N - 1)

    def test_receivers_of_several_classes(self):
        class D:
            def __init__(self):
                self.log = []

            @property
            def v(self):
                return self.log

            @v.setter
            def v(self, n):
                self.log.append(n)

        class Plain:
            pass

        objs = [C(), D(), S(), Plain()]
        for _ in range(N // 10):
            for o in objs:
                o.v = 7
        self.assertEqual(objs[0]._v, 7)
        self.assertEqual(objs[1].log, [7] * (N // 10))
        self.assertEqual(objs[2]._v, 7)
        self.assertEqual(objs[3].v, 7)

    def test_class_assignment(self):
        class A:
            @property
            def v(self):
                return self._v

            @v.setter
            def v(self, n):
                self._v = n

        class B:
            @property
            def v(self):
                return self._v

            @v.setter
            def v(self, n):
                self._v = n + 100

        o = store_local(A(), N)
        o.__class__ = B
        store_local(o, 2)
        self.assertEqual(o._v, 101)

    def test_setter_raises(self):
        class K:
            @property
            def v(self):
                return self._v

            @v.setter
            def v(self, n):
                if n < 0:
                    raise ValueError(n)
                self._v = n

        o = store_local(K(), N)
        with self.assertRaises(ValueError):
            o.v = -1
        self.assertEqual(o._v, N - 1)


if __name__ == "__main__":
    unittest.main()
