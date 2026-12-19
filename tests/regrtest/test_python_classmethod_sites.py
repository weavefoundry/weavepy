"""`Class.method(...)` of a Python class method, read off the class at a
site that remembers the class's entry, in loops short enough to stay
interpreted: inheritance, the method replaced on the class or a base,
other descriptors, metaclasses, and a changed MRO."""

import unittest


def call_m(cls, n):
    out = []
    for i in range(n):
        out.append(cls.m(i))
    return out


class PythonClassMethodSites(unittest.TestCase):
    def test_own_and_inherited(self):
        class A:
            @classmethod
            def m(cls, x):
                return (cls.__name__, x)

        class B(A):
            pass

        self.assertEqual(call_m(A, 300)[-1], ("A", 299))
        self.assertEqual(call_m(B, 300)[-1], ("B", 299))
        got = [call_m(c, 1)[0] for c in (A, B, A, B)]
        self.assertEqual(got, [("A", 0), ("B", 0), ("A", 0), ("B", 0)])

    def test_replaced_on_class_and_base(self):
        class A:
            @classmethod
            def m(cls, x):
                return ("old", cls.__name__)

        class B(A):
            pass

        def run(cls):
            out = []
            for i in range(300):
                if i == 100:
                    A.m = classmethod(lambda cls, x: ("new", cls.__name__))
                elif i == 200:
                    B.m = staticmethod(lambda x: ("static", x))
                out.append(cls.m(i))
            return out

        got = run(B)
        self.assertEqual(got[99], ("old", "B"))
        self.assertEqual(got[100], ("new", "B"))
        self.assertEqual(got[200], ("static", 200))
        del B.m
        self.assertEqual(call_m(B, 1), [("new", "B")])
        A.m = 5
        with self.assertRaises(TypeError):
            call_m(B, 1)

    def test_classmethod_over_other_callables(self):
        class A:
            m = classmethod(len)

        class B:
            def __init__(self, x):
                self.x = x

            m = classmethod(lambda cls, x: cls(x))

        for _ in range(300):
            self.assertEqual(B.m(3).x, 3)
        with self.assertRaises(TypeError):
            A.m(1)

    def test_metaclass_getattribute(self):
        class Meta(type):
            def __getattribute__(cls, name):
                if name == "m":
                    return lambda x: ("meta", x)
                return super().__getattribute__(name)

        class A(metaclass=Meta):
            @classmethod
            def m(cls, x):
                return ("class", x)

        class B:
            @classmethod
            def m(cls, x):
                return ("class", x)

        for i in range(300):
            self.assertEqual(A.m(i), ("meta", i))
            self.assertEqual(B.m(i), ("class", i))

    def test_mro_changed(self):
        class A:
            @classmethod
            def m(cls, x):
                return "A"

        class C:
            @classmethod
            def m(cls, x):
                return "C"

        class B(A):
            pass

        self.assertEqual(call_m(B, 300)[-1], "A")
        B.__bases__ = (C,)
        self.assertEqual(call_m(B, 1), ["C"])


if __name__ == "__main__":
    unittest.main()
