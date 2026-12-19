"""`obj.__dict__` follows later changes to the class and its bases.

The interpreter remembers, per class version, that a class's instances
read `__dict__` as their own dict. Giving the class (or a base) a
`__getattribute__` must be seen at the next read, and a subclass with a
`__dict__` of its own reads that.
"""

import unittest


class FakeDict:
    def __get__(self, obj, owner=None):
        return {"fake": True}


class ManagedDictVerdict(unittest.TestCase):
    def read_all(self, objs):
        return [o.__dict__ for o in objs]

    def test_plain_reads(self):
        class P:
            pass

        o = P()
        o.a = 1
        for _ in range(50):
            self.assertEqual(o.__dict__, {"a": 1})
            self.assertIs(o.__dict__, o.__dict__)

    def test_subclass_with_dict_descriptor(self):
        class P:
            pass

        class Q(P):
            __dict__ = FakeDict()

        p, q = P(), Q()
        p.a = 1
        for _ in range(20):
            self.assertEqual(p.__dict__, {"a": 1})
            self.assertEqual(q.__dict__, {"fake": True})

    def test_base_gains_getattribute(self):
        class B:
            pass

        class C(B):
            pass

        o = C()
        o.x = 2
        for _ in range(20):
            self.assertEqual(o.__dict__, {"x": 2})

        def ga(self, name):
            if name == "__dict__":
                return "intercepted"
            return object.__getattribute__(self, name)

        B.__getattribute__ = ga
        for _ in range(20):
            self.assertEqual(o.__dict__, "intercepted")
        del B.__getattribute__
        for _ in range(20):
            self.assertEqual(o.__dict__, {"x": 2})

    def test_getattr_does_not_hide_dict(self):
        class G:
            def __getattr__(self, name):
                return "missing:" + name

        o = G()
        o.y = 3
        for _ in range(20):
            self.assertEqual(o.__dict__, {"y": 3})
            self.assertEqual(o.zz, "missing:zz")

    def test_dict_get_idiom(self):
        class P:
            pass

        o = P()
        o.k = 5
        total = 0
        for i in range(300):
            total += o.__dict__.get("k", 0) + o.__dict__.get("zz", 0)
        self.assertEqual(total, 1500)


if __name__ == "__main__":
    unittest.main()
