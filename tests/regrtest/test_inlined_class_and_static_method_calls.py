"""Class and static methods called through an instance or a class
(`self.cm(x)`, `cls.cm(x)`, `self.sm(x)`) from loops long enough for
their bodies to run in line: the class they bind, subclass receivers,
an instance attribute shadowing the name, the class rebinding the name
mid-loop, mixed receivers at one site, and plain methods beside them."""

import unittest

N = 6000


class Base:
    scale = 2

    @classmethod
    def cm(cls, x):
        return (cls, x * cls.scale)

    @staticmethod
    def sm(x):
        return x + 1

    def m(self, x):
        return x - 1

    @classmethod
    def make(cls, x):
        return cls(x) if cls is not Base else ("base", x)

    def __init__(self, v=0):
        self.v = v

    def run_cm(self, n):
        out = []
        for i in range(n):
            out.append(self.cm(i))
        return out

    def run_sm(self, n):
        t = 0
        for i in range(n):
            t += self.sm(i)
        return t

    def run_mixed(self, n):
        t = 0
        for i in range(n):
            t += self.cm(i)[1] + self.sm(i) + self.m(i)
        return t

    @classmethod
    def run_cls(cls, n):
        t = 0
        for i in range(n):
            t += cls.cm(i)[1]
        return t


class Sub(Base):
    scale = 3


class Sub2(Base):
    @classmethod
    def cm(cls, x):
        return (cls, -x)


class ClassAndStatic(unittest.TestCase):
    def test_binds_the_receivers_class(self):
        out = Base().run_cm(N)
        self.assertTrue(all(c is Base for c, _ in out))
        self.assertEqual(out[-1][1], (N - 1) * 2)
        out = Sub().run_cm(N)
        self.assertTrue(all(c is Sub for c, _ in out))
        self.assertEqual(out[-1][1], (N - 1) * 3)

    def test_static_and_mixed(self):
        self.assertEqual(Base().run_sm(N), sum(range(N)) + N)
        want = sum(2 * i + (i + 1) + (i - 1) for i in range(N))
        self.assertEqual(Base().run_mixed(N), want)

    def test_through_the_class(self):
        self.assertEqual(Base.run_cls(N), 2 * sum(range(N)))
        self.assertEqual(Sub.run_cls(N), 3 * sum(range(N)))

    def test_mixed_receivers_one_site(self):
        objs = [Base(), Sub(), Sub2(), Base(), Sub()]

        def go(n):
            res = []
            for i in range(n):
                o = objs[i % len(objs)]
                res.append(o.cm(i))
            return res

        res = go(N)
        for i, (c, v) in enumerate(res):
            o = objs[i % len(objs)]
            self.assertIs(c, type(o))
            if type(o) is Sub2:
                self.assertEqual(v, -i)
            else:
                self.assertEqual(v, i * type(o).scale)

    def test_instance_shadows_the_name(self):
        b = Base()

        def go(n):
            t = []
            for i in range(n):
                if i == n // 2:
                    b.cm = lambda x: ("own", x)
                t.append(b.cm(i))
            return t

        res = go(N)
        self.assertIs(res[0][0], Base)
        self.assertEqual(res[-1], ("own", N - 1))
        del b.cm
        self.assertIs(b.cm(1)[0], Base)

    def test_class_rebinds_the_name(self):
        class K(Base):
            pass

        k = K()

        def go(n):
            out = []
            for i in range(n):
                if i == n // 2:
                    K.cm = classmethod(lambda cls, x: ("new", cls, x))
                out.append(k.cm(i))
            return out

        res = go(N)
        self.assertEqual(res[0], (K, 0))
        self.assertEqual(res[-1], ("new", K, N - 1))
        K.cm = staticmethod(lambda x: ("static", x))
        self.assertEqual(go(10)[-1][0], "new")
        del K.cm
        self.assertEqual(k.cm(2), (K, 4))

    def test_switch_to_plain_function(self):
        class K(Base):
            pass

        k = K()

        def go(n):
            out = []
            for i in range(n):
                if i == n // 2:
                    K.cm = lambda self, x: ("plain", self, x)
                out.append(k.cm(i))
            return out

        res = go(N)
        self.assertEqual(res[0], (K, 0))
        self.assertEqual(res[-1], ("plain", k, N - 1))

    def test_constructor_through_class_method(self):
        class Rec(Base):
            pass

        def go(n):
            r = Rec()
            out = None
            for i in range(n):
                out = r.make(i)
            return out

        res = go(N)
        self.assertIsInstance(res, Rec)
        self.assertEqual(res.v, N - 1)
        self.assertEqual(Base().make(5), ("base", 5))

    def test_exception_in_class_method(self):
        class E(Base):
            @classmethod
            def cm(cls, x):
                if x == N - 3:
                    raise ValueError(cls.__name__)
                return (cls, x)

        e = E()
        with self.assertRaises(ValueError) as cm:
            e.run_cm(N)
        self.assertEqual(str(cm.exception), "E")

    def test_keyword_arguments(self):
        class KW:
            @classmethod
            def cm(cls, a, b=10):
                return a + b

            @staticmethod
            def sm(a, b=10):
                return a * b

            def go(self, n):
                t = 0
                for i in range(n):
                    t += self.cm(i, b=1) + self.sm(i, b=2) + self.cm(i)
                return t

        self.assertEqual(
            KW().go(N), sum((i + 1) + i * 2 + (i + 10) for i in range(N))
        )


if __name__ == "__main__":
    unittest.main()
