"""Constructors whose __init__ only stores its parameters, keyword-only
ones left at their defaults (built without an __init__ frame once hot)."""

import unittest

N = 300


class B:
    def __init__(self, x, y=0, *, z=None):
        self.x = x
        self.y = y
        self.z = z


class Order:
    def __init__(self, a, *, b=2, c=3):
        self.c = c
        self.a = a
        self.b = b
        self.b2 = b


class Shared:
    def __init__(self, x, *, box=[]):
        self.x = x
        self.box = box


class Required:
    def __init__(self, x, *, z):
        self.x = x
        self.z = z


class Slotted:
    __slots__ = ("x", "z")

    def __init__(self, x, *, z="d"):
        self.x = x
        self.z = z


class Prop:
    def __init__(self, x, *, z=1):
        self.x = x
        self.z = z

    @property
    def z(self):
        return self._z * 10

    @z.setter
    def z(self, v):
        self._z = v


def build(cls, n, *args):
    return [cls(i, *args) for i in range(n)]


class StoreInitKwonlyTest(unittest.TestCase):
    def test_defaults_fill(self):
        for o in build(B, N):
            self.assertEqual((o.y, o.z), (0, None))
        objs = [B(i, 5) for i in range(N)]
        self.assertEqual([o.x for o in objs], list(range(N)))
        self.assertTrue(all(o.y == 5 and o.z is None for o in objs))
        self.assertEqual(vars(B(1)), {"x": 1, "y": 0, "z": None})

    def test_keyword_passed(self):
        for i in range(N):
            o = B(i, z=i)
            self.assertEqual((o.x, o.y, o.z), (i, 0, i))
            p = B(i)
            self.assertIsNone(p.z)

    def test_store_order_and_reuse(self):
        for o in build(Order, N):
            self.assertEqual(vars(o), {"c": 3, "a": o.a, "b": 2, "b2": 2})
        self.assertEqual(list(vars(Order(1))), ["c", "a", "b", "b2"])

    def test_default_object_is_shared(self):
        objs = build(Shared, N)
        self.assertTrue(all(o.box is objs[0].box for o in objs))
        self.assertIs(objs[0].box, Shared.__init__.__kwdefaults__["box"])

    def test_kwdefaults_rebound(self):
        class K:
            def __init__(self, x, *, z=1):
                self.x = x
                self.z = z

        self.assertTrue(all(o.z == 1 for o in build(K, N)))
        K.__init__.__kwdefaults__ = {"z": 7}
        self.assertTrue(all(o.z == 7 for o in build(K, N)))
        K.__init__.__kwdefaults__ = None
        with self.assertRaises(TypeError):
            K(1)
        self.assertEqual(K(1, z=2).z, 2)

    def test_required_keyword_only(self):
        for i in range(N):
            self.assertEqual(Required(i, z=i).z, i)
        for _ in range(50):
            with self.assertRaises(TypeError):
                Required(1)

    def test_slots(self):
        for o in build(Slotted, N):
            self.assertEqual(o.z, "d")
        self.assertFalse(hasattr(Slotted(1), "__dict__"))

    def test_property_setter(self):
        for o in build(Prop, N):
            self.assertEqual(o.z, 10)
            self.assertEqual(o._z, 1)

    def test_init_replaced(self):
        class R:
            def __init__(self, x, *, z=1):
                self.x = x
                self.z = z

        self.assertTrue(all(o.z == 1 for o in build(R, N)))

        def init(self, x, *, z=2):
            self.x = x
            self.w = z

        R.__init__ = init
        objs = build(R, N)
        self.assertTrue(all(vars(o) == {"x": o.x, "w": 2} for o in objs))

    def test_subclass(self):
        class Sub(B):
            pass

        for o in build(Sub, N):
            self.assertEqual((type(o), o.y, o.z), (Sub, 0, None))


if __name__ == "__main__":
    unittest.main()
