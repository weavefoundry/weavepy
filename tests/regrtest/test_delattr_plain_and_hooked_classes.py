"""delattr() and del obj.attr in warm loops over plain instances, slotted
instances, property deleters, descriptors with __delete__, a class whose
__delattr__ is its own, one patched mid-loop, and missing attributes."""

import unittest

N = 600


class P:
    pass


class S:
    __slots__ = ("a", "b")


class Prop:
    def __init__(self):
        self.log = []

    @property
    def v(self):
        return 1

    @v.deleter
    def v(self):
        self.log.append("del v")


class Desc:
    def __get__(self, obj, cls=None):
        return 1

    def __set__(self, obj, value):
        pass

    def __delete__(self, obj):
        obj.log.append("delete")


class WithDesc:
    d = Desc()

    def __init__(self):
        self.log = []


class Hooked:
    def __init__(self):
        self.log = []

    def __delattr__(self, name):
        self.log.append(name)
        object.__delattr__(self, name)


class DelattrTest(unittest.TestCase):
    def test_plain(self):
        p = P()
        for i in range(N):
            p.z = i
            delattr(p, "z")
            self.assertFalse(hasattr(p, "z"))
            p.w = i
            del p.w
        self.assertEqual(vars(p), {})

    def test_missing(self):
        p = P()
        for _ in range(N):
            with self.assertRaises(AttributeError) as cm:
                delattr(p, "nope")
            self.assertIn("nope", str(cm.exception))

    def test_slots(self):
        s = S()
        for i in range(N):
            s.a = i
            delattr(s, "a")
            with self.assertRaises(AttributeError):
                s.a
            with self.assertRaises(AttributeError):
                delattr(s, "a")

    def test_property_and_descriptor(self):
        pr, wd = Prop(), WithDesc()
        for _ in range(N):
            delattr(pr, "v")
            del wd.d
        self.assertEqual(pr.log, ["del v"] * N)
        self.assertEqual(wd.log, ["delete"] * N)

    def test_own_delattr(self):
        h = Hooked()
        for i in range(N):
            h.z = i
            delattr(h, "z")
        self.assertEqual(h.log, ["z"] * N)

    def test_patched_mid_loop(self):
        class Q:
            pass

        q = Q()
        seen = []
        for i in range(N):
            if i == N // 2:
                Q.__delattr__ = lambda self, name: seen.append(name)
            q.z = i
            delattr(q, "z")
        self.assertEqual(seen, ["z"] * (N - N // 2))
        self.assertEqual(q.z, N - 1)

    def test_class_attribute_not_deleted_through_instance(self):
        class C:
            k = 1

        c = C()
        for _ in range(N):
            with self.assertRaises(AttributeError):
                delattr(c, "k")
        self.assertEqual(C.k, 1)


if __name__ == "__main__":
    unittest.main()
