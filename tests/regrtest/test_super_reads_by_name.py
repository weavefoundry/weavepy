"""getattr(), hasattr(), and the like of a super object: what comes after its
class in the order of the instance's, whatever other super objects lack."""

import operator
import unittest


class Base:
    kind = "base"

    def greet(self):
        return "hello"

    @property
    def twice(self):
        return self.n * 2

    @classmethod
    def made(cls):
        return cls.__name__

    @staticmethod
    def fixed():
        return 7

    def __len__(self):
        return 3

    def __getitem__(self, i):
        return i


class Child(Base):
    kind = "child"

    def __init__(self):
        self.n = 4
        self.own = 1

    def greet(self):
        if hasattr(super(), "greet"):
            return "child " + super().greet()
        return "nobody"

    def fallback(self, name):
        return getattr(super(), name, "none")

    def has(self, name):
        return hasattr(super(), name)

    def raises(self, name):
        try:
            getattr(super(), name)
        except AttributeError as e:
            return str(e)
        return None


class Bare:
    def fallback(self, name):
        return getattr(super(), name, "none")

    def has(self, name):
        return hasattr(super(), name)


class Traced(super):
    pass


class Super(unittest.TestCase):
    def check(self, child, bare):
        self.assertEqual(child.greet(), "child hello")
        self.assertEqual(child.fallback("greet")(), "hello")
        self.assertEqual(child.fallback("kind"), "base")
        self.assertEqual(child.fallback("twice"), 8)
        self.assertEqual(child.fallback("made")(), "Child")
        self.assertEqual(child.fallback("fixed")(), 7)
        self.assertEqual(child.fallback("__len__")(), 3)
        self.assertEqual(child.fallback("__getitem__")(5), 5)
        self.assertEqual(child.fallback("own"), "none")
        self.assertEqual(child.fallback("fallback"), "none")
        self.assertEqual(child.raises("own"), "'super' object has no attribute 'own'")
        self.assertIsNone(child.raises("greet"))
        for name in ("greet", "kind", "twice", "made", "fixed", "__len__", "__getitem__", "__init__", "__class__"):
            self.assertTrue(child.has(name), name)
            self.assertEqual(bare.has(name), name in ("__init__", "__class__"), name)
        for name in ("own", "n", "__iter__", "has", "__call__"):
            self.assertFalse(child.has(name), name)
            self.assertFalse(bare.has(name), name)
        self.assertEqual(bare.fallback("greet"), "none")

    def test_methods(self):
        child, bare = Child(), Bare()
        for _ in range(300):
            self.check(child, bare)

    def test_bare_first(self):
        class Late(Base):
            pass

        bare = Bare()
        for _ in range(50):
            self.assertFalse(bare.has("later"))
        late = Late()
        for i in range(50):
            self.assertEqual(hasattr(super(Late, late), "later"), i >= 25)
            if i == 24:
                Base.later = 1
        del Base.later
        self.assertFalse(hasattr(super(Late, late), "later"))

    def test_from_outside(self):
        child = Child()
        for kind in (super, Traced):
            for _ in range(100):
                s = kind(Child, child)
                self.assertTrue(hasattr(s, "greet"))
                self.assertEqual(getattr(s, "kind"), "base")
                self.assertEqual(getattr(s, "greet", None)(), "hello")
                self.assertIsNone(getattr(s, "own", None))
                self.assertEqual(operator.attrgetter("kind")(s), "base")
                self.assertEqual(operator.methodcaller("greet")(s), "hello")
                self.assertEqual(list(map(lambda n: hasattr(s, n), ["greet", "own"])), [True, False])
                self.assertIs(getattr(s, "__self__"), child)
                self.assertIs(getattr(s, "__thisclass__"), Child)
                self.assertIs(getattr(s, "__self_class__"), Child)
                self.assertIs(getattr(s, "__class__"), kind)

    def test_of_a_class(self):
        class Meta(type):
            def named(cls):
                return "meta"

        class A(metaclass=Meta):
            def f(self):
                return 1

        class B(A):
            def f(self):
                return 2

            @classmethod
            def g(cls):
                return hasattr(super(), "f"), getattr(super(), "f", None), hasattr(super(), "named")

        for _ in range(100):
            self.assertEqual(B.g(), (True, A.f, False))

    def test_unbound(self):
        s = super(Child)
        for _ in range(100):
            self.assertFalse(hasattr(s, "greet"))
            self.assertIsNone(getattr(s, "kind", None))

    def test_cooperative(self):
        calls = []

        class Root:
            pass

        class Left(Root):
            def close(self):
                calls.append("left")
                if hasattr(super(), "close"):
                    super().close()

        class Right(Root):
            def close(self):
                calls.append("right")
                f = getattr(super(), "close", None)
                if f is not None:
                    f()

        class Both(Left, Right):
            pass

        for _ in range(100):
            calls.clear()
            Both().close()
            self.assertEqual(calls, ["left", "right"])
            calls.clear()
            Left().close()
            self.assertEqual(calls, ["left"])


if __name__ == "__main__":
    unittest.main()
