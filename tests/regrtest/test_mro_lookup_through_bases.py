"""Class attribute lookups on classes made over shared bases (as `email`
makes a header class per header), answered from the bases' own lookups:
diamonds, bases that disagree, names that move on a base after a subclass
looked them up, `__bases__` reassignment, and a metaclass `mro()`."""

import unittest


class SharedBases(unittest.TestCase):
    def test_fresh_classes_over_two_bases(self):
        class Base:
            kind = "base"

            def describe(self):
                return "base"

        class Mixin:
            flavor = "mixin"

            def describe(self):
                return "mixin"

        for i in range(500):
            cls = type("_H%d" % i, (Mixin, Base), {})
            self.assertEqual(cls.kind, "base")
            self.assertEqual(cls.flavor, "mixin")
            self.assertEqual(cls().describe(), "mixin")
            self.assertFalse(hasattr(cls, "missing"))
            self.assertIs(cls.__repr__, object.__repr__)
            cls2 = type("_G%d" % i, (Base, Mixin), {})
            self.assertEqual(cls2().describe(), "base")

    def test_diamond_takes_the_merge_order(self):
        class A:
            def f(self):
                return "A"

        class B(A):
            pass

        class C(A):
            def f(self):
                return "C"

        for _ in range(300):
            D = type("D", (B, C), {})
            # B finds A.f, C finds C.f: the merge puts C before A.
            self.assertEqual(D().f(), "C")
            self.assertEqual([k.__name__ for k in D.__mro__], ["D", "B", "C", "A", "object"])
            E = type("E", (B,), {})
            self.assertEqual(E().f(), "A")

    def test_shared_owner_through_both_bases(self):
        class Root:
            x = 1

        class L(Root):
            pass

        class R(Root):
            pass

        for _ in range(300):
            K = type("K", (L, R), {})
            self.assertEqual(K.x, 1)

    def test_base_changes_after_lookup(self):
        class Base:
            pass

        class Other:
            pass

        made = [type("_S%d" % i, (Base, Other), {}) for i in range(50)]
        for cls in made:
            self.assertFalse(hasattr(cls, "late"))
        Other.late = "other"
        for cls in made:
            self.assertEqual(cls.late, "other")
        Base.late = "base"
        for cls in made:
            self.assertEqual(cls.late, "base")
        del Base.late
        for cls in made:
            self.assertEqual(cls.late, "other")
        del Other.late
        for cls in made:
            self.assertFalse(hasattr(cls, "late"))

    def test_bases_reassigned(self):
        class A:
            v = "A"

        class B:
            v = "B"

        class C:
            w = "C"

        X = type("X", (A, C), {})
        self.assertEqual((X.v, X.w), ("A", "C"))
        X.__bases__ = (B, C)
        self.assertEqual((X.v, X.w), ("B", "C"))
        Y = type("Y", (X,), {})
        self.assertEqual(Y.v, "B")
        X.__bases__ = (A, C)
        self.assertEqual((X.v, Y.v), ("A", "A"))

    def test_custom_mro(self):
        class A:
            v = "A"

        class B:
            v = "B"

        class Reverse(type):
            def mro(cls):
                head, *rest = super().mro()
                return [head] + list(reversed(rest[:-1])) + [rest[-1]]

        Z = Reverse("Z", (A, B), {})
        self.assertEqual([k.__name__ for k in Z.__mro__], ["Z", "B", "A", "object"])
        self.assertEqual(Z.v, "B")
        # (A subclass gets the metaclass, so its MRO is reversed too.)
        W = type("W", (Z,), {})
        self.assertEqual([k.__name__ for k in W.__mro__], ["W", "A", "B", "Z", "object"])
        self.assertEqual(W.v, "A")


if __name__ == "__main__":
    unittest.main()
