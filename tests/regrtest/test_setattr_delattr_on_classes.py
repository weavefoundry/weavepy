"""setattr() and delattr() on classes: exact and subclassed str names,
metaclass hooks and descriptors, replaced values whose finalizers touch
the class, and reads through instances and subclasses, in loops long
enough for every tier."""

import unittest

N = 3000


class S(str):
    pass


class Plain:
    pass


class Log(type):
    seen = []

    def __setattr__(cls, name, value):
        Log.seen.append(("set", name))
        super().__setattr__(name, value)

    def __delattr__(cls, name):
        Log.seen.append(("del", name))
        super().__delattr__(name)


class Hooked(metaclass=Log):
    pass


class Doubling:
    def __set__(self, cls, value):
        type.__setattr__(cls, "_stored", value * 2)

    def __get__(self, cls, owner=None):
        return cls._stored


class DescMeta(type):
    v = Doubling()


class WithDesc(metaclass=DescMeta):
    _stored = 0


class SetattrDelattrOnClasses(unittest.TestCase):
    def test_plain_class_store_and_delete(self):
        class C:
            pass

        class D(C):
            pass

        c, d = C(), D()
        for i in range(N):
            setattr(C, "x", i)
            self.assertEqual(c.x, i)
            self.assertEqual(D.x, i)
            if i % 3 == 0:
                delattr(C, "x")
                self.assertFalse(hasattr(d, "x"))
        self.assertEqual(C.x, N - 1)

    def test_names_that_are_not_exact_str(self):
        class C:
            pass

        for i in range(N):
            setattr(C, S("y"), i)
            self.assertEqual(C.y, i)
            self.assertIs(type(next(k for k in C.__dict__ if k == "y")), str)
            delattr(C, S("y"))
            self.assertNotIn("y", C.__dict__)
        with self.assertRaises(TypeError):
            setattr(C, 5, 1)
        with self.assertRaises(TypeError):
            delattr(C, None)
        with self.assertRaises(AttributeError):
            delattr(C, "missing")

    def test_same_object_and_replacement(self):
        class C:
            a = 1

        obj = object()
        for i in range(N):
            setattr(C, "a", obj)
            setattr(C, "a", obj)
            self.assertIs(C.a, obj)
            setattr(C, "a", i)
            self.assertEqual(C().a, i)

    def test_finalizer_of_replaced_value_reads_the_class(self):
        class C:
            pass

        seen = []

        class Dying:
            def __del__(self):
                seen.append(C.__dict__.get("v"))
                C.side = len(seen)

        for i in range(N // 10):
            setattr(C, "v", Dying())
            setattr(C, "v", i)
            self.assertEqual(seen[-1], i)
        self.assertEqual(C.side, N // 10)

    def test_metaclass_hooks_run(self):
        Log.seen = []
        for i in range(N):
            setattr(Hooked, "x", i)
            delattr(Hooked, "x")
        self.assertEqual(len(Log.seen), 2 * N)
        self.assertEqual(Log.seen[:2], [("set", "x"), ("del", "x")])
        self.assertFalse(hasattr(Hooked, "x"))

    def test_metaclass_data_descriptor(self):
        for i in range(N):
            setattr(WithDesc, "v", i)
            self.assertEqual(WithDesc._stored, 2 * i)
        self.assertNotIn("v", WithDesc.__dict__)

    def test_immutable_and_special_names(self):
        with self.assertRaises(TypeError):
            setattr(int, "x", 1)
        with self.assertRaises(TypeError):
            delattr(str, "upper")

        class C:
            pass

        for i in range(N // 10):
            setattr(C, "__qualname__", "Q%d" % i)
            self.assertEqual(C.__qualname__, "Q%d" % i)
            setattr(C, "__doc__", str(i))
            self.assertEqual(C.__doc__, str(i))
        with self.assertRaises(TypeError):
            setattr(C, "__qualname__", 3)
        with self.assertRaises(TypeError):
            delattr(C, "__name__")

    def test_dunder_methods_set_by_name(self):
        class C:
            pass

        c = C()
        for i in range(N // 10):
            setattr(C, "__len__", lambda self, i=i: i)
            self.assertEqual(len(c), i)
            setattr(C, "__getattr__", lambda self, n: n * 2)
            self.assertEqual(c.ab, "abab")
            delattr(C, "__getattr__")
            with self.assertRaises(AttributeError):
                c.ab


if __name__ == "__main__":
    unittest.main()
