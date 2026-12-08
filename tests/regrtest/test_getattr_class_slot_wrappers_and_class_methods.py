"""getattr() of a class's dunders that no dictionary on its MRO holds
(`object.__repr__`, `__dir__`), its class methods (`__init_subclass__`,
`__class_getitem__`, `__subclasshook__`), its `__doc__`, `__dict__` and
`__class__`, before and after the class changes; and a builtin method read
(not called) through an instance of a Python subclass of a builtin, with
the instance or the class shadowing it later, in loops long enough for
every tier."""

import collections
import typing
import unittest

N = 3000
T = typing.TypeVar("T")


class Plain:
    "plain doc"


class Gen(typing.Generic[T]):
    pass


class NoDoc:
    pass


class Hooks:
    @classmethod
    def __init_subclass__(cls, **kw):
        super().__init_subclass__(**kw)

    @classmethod
    def make(cls):
        return cls


class ListSub(list):
    pass


class DequeSub(collections.deque):
    pass


class ClassDunderReads(unittest.TestCase):
    def test_slot_wrappers(self):
        for _ in range(N):
            self.assertIs(getattr(Plain, "__repr__"), object.__repr__)
            self.assertIs(getattr(Gen, "__str__"), object.__str__)
            self.assertIs(getattr(Gen, "__format__"), object.__format__)
            self.assertIs(getattr(Plain, "__dir__"), object.__dir__)
            self.assertIs(getattr(Gen, "__sizeof__"), object.__sizeof__)
            self.assertIs(getattr(Plain, "__getstate__"), object.__getstate__)
            self.assertIs(getattr(ListSub, "__repr__"), list.__repr__)

    def test_override_after_warm_up(self):
        class C:
            pass

        seen = []
        for i in range(N):
            if i == N // 2:
                C.__repr__ = lambda self: "C!"
            seen.append(getattr(C, "__repr__"))
        self.assertIs(seen[0], object.__repr__)
        self.assertEqual(seen[-1](C()), "C!")
        del C.__repr__
        self.assertIs(getattr(C, "__repr__"), object.__repr__)

    def test_doc_dict_class(self):
        for _ in range(N):
            self.assertEqual(getattr(Plain, "__doc__"), "plain doc")
            self.assertIsNone(getattr(NoDoc, "__doc__"))
            self.assertIs(getattr(Plain, "__class__"), type)
            self.assertEqual(getattr(Plain, "__dict__")["__doc__"], "plain doc")
            self.assertIsNot(Plain.__dict__, None)
            self.assertEqual(getattr(Plain, "__module__"), __name__)

        class D:
            "first"

        docs = []
        for i in range(N):
            if i == N // 2:
                D.__doc__ = "second"
            docs.append(getattr(D, "__doc__"))
        self.assertEqual(docs[0], "first")
        self.assertEqual(docs[-1], "second")

    def test_class_methods(self):
        for _ in range(N):
            m = getattr(Hooks, "make")
            self.assertIs(m(), Hooks)
            self.assertIs(m.__self__, Hooks)
            g = getattr(Gen, "__class_getitem__")
            self.assertIs(g.__self__, Gen)
            self.assertIs(typing.get_origin(g(int)), Gen)
            h = getattr(Plain, "__subclasshook__")
            self.assertIs(h(int), NotImplemented)
            s = getattr(Hooks, "__init_subclass__")
            self.assertIs(s.__self__, Hooks)
            self.assertIsNot(getattr(Hooks, "make"), getattr(Hooks, "make"))

    def test_class_method_replaced(self):
        class E:
            @classmethod
            def who(cls):
                return "first"

        out = []
        for i in range(N):
            if i == N // 2:
                E.who = classmethod(lambda cls: "second")
            out.append(getattr(E, "who")())
        self.assertEqual(out[0], "first")
        self.assertEqual(out[-1], "second")

    def test_builtin_method_read_through_instance(self):
        lst = ListSub()
        dq = DequeSub()
        for i in range(N):
            ap = lst.append
            ap(i)
            pop = dq.append
            pop(i)
        self.assertEqual(len(lst), N)
        self.assertEqual(len(dq), N)

    def test_builtin_method_shadowed(self):
        class L(list):
            pass

        a = L()
        out = []
        for i in range(N):
            if i == N // 3:
                a.append = lambda x: out.append(("own", x))
            if i == 2 * N // 3:
                del a.append
                L.append = lambda self, x: out.append(("cls", x))
            a.append(i)
            m = a.append
            m(-i)
        self.assertEqual(len(a), 2 * (N // 3))
        self.assertIn(("own", N // 3), out)
        self.assertIn(("cls", N - 1), out)


if __name__ == "__main__":
    unittest.main()
