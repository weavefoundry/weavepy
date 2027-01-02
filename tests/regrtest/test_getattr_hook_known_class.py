"""A read that a class's Python `__getattr__` answers, at a site that saw
the hook answer before for the class's version: an instance that gains
the attribute, a class that gains it, a slot member, a replaced hook, a
receiver of another class, and a hook body that calls `dict.get` with a
missing key, a present one and an unhashable one all read as the full
lookup reads them."""

import unittest


class C:
    def __init__(self):
        self.data = {"x": 1, "y": 2}

    def __getattr__(self, name):
        return self.data.get(name, 0)


def read_x(o, n):
    out = []
    for _ in range(n):
        out.append(o.x)
    return out


def read_z(o, n):
    out = []
    for _ in range(n):
        out.append(o.z)
    return out


N = 3000


class GetattrHookKnownClassTests(unittest.TestCase):
    def test_hook_answers(self):
        self.assertEqual(read_x(C(), N), [1] * N)
        self.assertEqual(read_z(C(), N), [0] * N)

    def test_instance_gains_attribute(self):
        o = C()
        self.assertEqual(read_x(o, N), [1] * N)
        o.x = 7
        self.assertEqual(read_x(o, 3), [7] * 3)
        del o.x
        self.assertEqual(read_x(o, 3), [1] * 3)

    def test_instance_dict_replaced(self):
        o = C()
        read_x(o, N)
        o.__dict__ = {"data": {"x": 5}, "x": 9}
        self.assertEqual(read_x(o, 3), [9] * 3)

    def test_class_gains_attribute(self):
        class K(C):
            pass

        o = K()
        self.assertEqual(read_x(o, N), [1] * N)
        K.x = 42
        self.assertEqual(read_x(o, 3), [42] * 3)
        del K.x
        self.assertEqual(read_x(o, 3), [1] * 3)

    def test_base_gains_property(self):
        class B:
            def __getattr__(self, name):
                return "hook"

        class K(B):
            pass

        o = K()
        self.assertEqual(read_x(o, N), ["hook"] * N)
        B.x = property(lambda self: "prop")
        self.assertEqual(read_x(o, 3), ["prop"] * 3)

    def test_hook_replaced(self):
        class K(C):
            pass

        o = K()
        read_x(o, N)
        K.__getattr__ = lambda self, name: name * 2
        self.assertEqual(read_x(o, 3), ["xx"] * 3)

    def test_unset_slot_member(self):
        class K:
            __slots__ = ("x",)

            def __getattr__(self, name):
                return "hook-" + name

        o = K()
        self.assertEqual(read_x(o, N), ["hook-x"] * N)
        o.x = 3
        self.assertEqual(read_x(o, 3), [3] * 3)
        del o.x
        self.assertEqual(read_x(o, 3), ["hook-x"] * 3)

    def test_several_classes(self):
        class D:
            def __getattr__(self, name):
                return -1

        class Plain:
            x = "plain"

        objs = [C(), D(), Plain(), C()]
        for _ in range(N // 10):
            self.assertEqual([o.x for o in objs], [1, -1, "plain", 1])

    def test_dict_get_keys(self):
        d = {"a": 1, 2: "two", (1, 2): "pair"}

        def get(k):
            return d.get(k, "missing")

        for _ in range(N):
            self.assertEqual(get("a"), 1)
            self.assertEqual(get(2), "two")
            self.assertEqual(get(2.0), "two")
            self.assertEqual(get("b"), "missing")
            self.assertEqual(get((1, 2)), "pair")
        with self.assertRaises(TypeError):
            get([1])

    def test_dict_get_subclass(self):
        class M(dict):
            def get(self, key, default=None):
                return "sub"

        class K:
            def __init__(self, data):
                self.data = data

            def __getattr__(self, name):
                return self.data.get(name, 0)

        plain, sub = K({"x": 1}), K(M(x=1))
        for _ in range(N // 10):
            self.assertEqual(plain.x, 1)
            self.assertEqual(sub.x, "sub")

    def test_dict_get_key_with_eq(self):
        class Key:
            def __init__(self, v):
                self.v = v

            def __hash__(self):
                return hash(self.v)

            def __eq__(self, other):
                return other == self.v

        d = {"k": 1}

        def get(k):
            return d.get(k, 0)

        for _ in range(N):
            self.assertEqual(get("k"), 1)
        self.assertEqual(get(Key("k")), 1)
        self.assertEqual(get(Key("q")), 0)


if __name__ == "__main__":
    unittest.main()
