"""Calls of classes whose __new__ returns something that needs no __init__,
or whose parameters nothing asks for again."""
import sys
import unittest

N = 1200


class Expr:
    __slots__ = ("args", "extra")

    def __new__(cls, *args):
        self = object.__new__(cls)
        self.args = args
        return self


class Num(Expr):
    __slots__ = ()
    memo = {}

    def __new__(cls, v):
        got = cls.memo.get(v)
        if got is None:
            got = cls.memo[v] = Expr.__new__(cls, v)
        return got


class Pow(Expr):
    __slots__ = ()

    def __new__(cls, b, e=1, *, keep=False):
        if e == 1 and not keep:
            return b
        if e == 0:
            return None
        if e < 0:
            raise ValueError("negative %d" % e)
        return Expr.__new__(cls, b, e)


class Plain:
    pass


class Other:
    inits = 0

    def __new__(cls, x):
        return Plain() if x else object.__new__(cls)

    def __init__(self, x):
        Other.inits += 1
        self.x = x


class Parent:
    def __new__(cls, kind, *rest):
        if cls is Parent:
            cls = Child if kind else Quiet
        return object.__new__(cls)


class Child(Parent):
    inits = 0

    def __init__(self, kind, *rest):
        Child.inits += 1
        self.got = (kind,) + rest


class Quiet(Parent):
    pass


def num(v):
    return Num(v)


def power(b, e):
    return Pow(b, e)


class NewTests(unittest.TestCase):
    def test_memo(self):
        a = num(3)
        for i in range(N):
            self.assertIs(num(3), a)
            self.assertEqual(num(i).args, (i,))

    def test_other_results(self):
        x = Num(1)
        for _ in range(N):
            self.assertIs(power(x, 1), x)
            self.assertIsNone(power(x, 0))
            p = power(x, 2)
            self.assertIs(type(p), Pow)
            self.assertEqual(p.args, (x, 2))
            self.assertEqual(power("s", 1), "s")
            self.assertEqual(Pow(x).args, (1,))
            self.assertEqual(Pow(x, keep=True).args, (x, 1))

    def test_raises(self):
        for i in range(N):
            with self.assertRaisesRegex(ValueError, "negative -%d$" % (i + 1)):
                power(1, -i - 1)
            with self.assertRaises(TypeError):
                num()
        with self.assertRaises(TypeError):
            Pow()
        with self.assertRaises(TypeError):
            Pow(1, 2, 3)

    def test_unrelated_class(self):
        Other.inits = 0
        for i in range(N):
            self.assertIs(type(Other(1)), Plain)
            o = Other(0)
            self.assertEqual((type(o), o.x), (Other, 0))
        self.assertEqual(Other.inits, N)

    def test_subclass_made_inside(self):
        Child.inits = 0

        def make(kind, *rest):
            return Parent(kind, *rest)

        def make1(kind):
            return Parent(kind)

        for i in range(N):
            c = make(1, i, "r")
            self.assertEqual((type(c), c.got), (Child, (1, i, "r")))
            c = make1(2)
            self.assertEqual((type(c), c.got), (Child, (2,)))
            q = make(0, i)
            self.assertIs(type(q), Quiet)
            self.assertEqual(vars(q), {})
        self.assertEqual(Child.inits, 2 * N)

    def test_parameters_changed(self):
        class C:
            def __new__(cls, a, b=2, *rest):
                self = object.__new__(cls)
                a = a + 1
                del b
                return self

            def __init__(self, a, b=2, *rest):
                self.got = (a, b, rest)

        for i in range(N):
            self.assertEqual(C(i).got, (i, 2, ()))
            self.assertEqual(C(i, 5, 6).got, (i, 5, (6,)))

    def test_init_added_later(self):
        class C:
            def __new__(cls, a):
                return object.__new__(cls)

        def make(i):
            return C(i)

        for i in range(N):
            self.assertEqual(vars(make(i)), {})
        C.__init__ = lambda self, a: setattr(self, "a", a)
        for i in range(N):
            self.assertEqual(vars(make(i)), {"a": i})

    def test_init_added_inside(self):
        class C:
            def __new__(cls, a):
                if a == N - 2:
                    cls.__init__ = init
                return object.__new__(cls)

        def init(self, a):
            self.a = a

        got = [vars(C(i)) for i in range(N)]
        self.assertEqual(got[: N - 2], [{}] * (N - 2))
        self.assertEqual(got[N - 2:], [{"a": N - 2}, {"a": N - 1}])

    def test_init_replaced_inside(self):
        class C:
            def __new__(cls, a):
                if a % 100 == 50:
                    def init(self, b):
                        self.a = (a, b)
                    cls.__init__ = init
                return object.__new__(cls)

            def __init__(self, a):
                self.a = a

        for i in range(N):
            want = i if i < 50 else ((i - 50) // 100 * 100 + 50, i)
            self.assertEqual(C(i).a, want)

    def test_arguments_released(self):
        log = []

        class D:
            def __init__(self, n):
                self.n = n

            def __del__(self):
                log.append(self.n)

        class C:
            def __new__(cls, d):
                return cls

        for i in range(N):
            self.assertIs(C(D(i)), C)
            self.assertEqual(log[-1], i)

    def test_frames(self):
        names = set()

        class C:
            def __new__(cls, a):
                f = sys._getframe()
                names.add((f.f_code.co_name, f.f_back.f_code.co_name, f.f_locals["a"]))
                return a

        def caller():
            return C(4)

        for _ in range(N):
            self.assertEqual(caller(), 4)
        self.assertEqual(names, {("__new__", "caller", 4)})


if __name__ == "__main__":
    unittest.main()
