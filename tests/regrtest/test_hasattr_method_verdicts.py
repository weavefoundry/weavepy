"""hasattr() of a method a class supplies, asked often enough to be
remembered, then asked again after the class, a base, the instance's
class or its attribute access changes."""

import threading
import unittest

N = 300


class HasattrMethodVerdicts(unittest.TestCase):
    def test_python_method(self):
        class C:
            def m(self):
                return 1

        c = C()
        for _ in range(N):
            self.assertTrue(hasattr(c, "m"))
        del C.m
        self.assertFalse(hasattr(c, "m"))
        C.m = lambda self: 2
        self.assertTrue(hasattr(c, "m"))
        C.m = 5
        self.assertTrue(hasattr(c, "m"))
        del C.m
        self.assertFalse(hasattr(c, "m"))

    def test_base_method_removed(self):
        class B:
            def m(self):
                return 1

        class C(B):
            pass

        c = C()
        for _ in range(N):
            self.assertTrue(hasattr(c, "m"))
        del B.m
        self.assertFalse(hasattr(c, "m"))

    def test_class_assignment(self):
        class A:
            def m(self):
                return 1

        class B:
            pass

        x = A()
        for _ in range(N):
            self.assertTrue(hasattr(x, "m"))
        x.__class__ = B
        self.assertFalse(hasattr(x, "m"))
        x.__class__ = A
        self.assertTrue(hasattr(x, "m"))

    def test_getattribute_added_later(self):
        class C:
            def m(self):
                return 1

        c = C()
        for _ in range(N):
            self.assertTrue(hasattr(c, "m"))

        def ga(self, name):
            if name == "m":
                raise AttributeError(name)
            return object.__getattribute__(self, name)

        C.__getattribute__ = ga
        self.assertFalse(hasattr(c, "m"))
        del C.__getattribute__
        self.assertTrue(hasattr(c, "m"))

    def test_getattribute_class_never_remembered(self):
        flip = [True]

        class C:
            def m(self):
                return 1

            def __getattribute__(self, name):
                if name == "m" and not flip[0]:
                    raise AttributeError(name)
                return object.__getattribute__(self, name)

        c = C()
        for _ in range(N):
            self.assertTrue(hasattr(c, "m"))
        flip[0] = False
        self.assertFalse(hasattr(c, "m"))

    def test_shadowing_instance_value(self):
        class C:
            def m(self):
                return 1

        c = C()
        for _ in range(N):
            self.assertTrue(hasattr(c, "m"))
        c.m = None
        self.assertTrue(hasattr(c, "m"))
        del c.m
        self.assertTrue(hasattr(c, "m"))

    def test_rlock_and_condition(self):
        r = threading.RLock()
        for _ in range(N):
            self.assertTrue(hasattr(r, "_is_owned"))
            self.assertFalse(hasattr(r, "_no_such_thing"))
            c = threading.Condition(r)
            with c:
                c.notify()
                self.assertTrue(c._is_owned())
        self.assertFalse(c._is_owned())

    def test_subclass_with_property(self):
        class B:
            def m(self):
                return 1

        class C(B):
            pass

        c = C()
        for _ in range(N):
            self.assertTrue(hasattr(c, "m"))

        def broken(self):
            raise AttributeError("gone")

        C.m = property(broken)
        self.assertFalse(hasattr(c, "m"))


if __name__ == "__main__":
    unittest.main()
