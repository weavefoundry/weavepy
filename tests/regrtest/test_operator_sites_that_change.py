"""One operator or built-in call over instances, numbers and what changes."""
import decimal
import sys
import unittest


class Vec:
    def __init__(self, x):
        self.x = x

    def __add__(self, o):
        if isinstance(o, Vec):
            return Vec(self.x + o.x)
        if isinstance(o, int):
            return Vec(self.x + o)
        return NotImplemented

    def __mul__(self, k):
        return Vec(self.x * k)

    def __abs__(self):
        return -self.x if self.x < 0 else self.x

    def __len__(self):
        return self.x

    def __repr__(self):
        return "Vec(%d)" % self.x

    def __hash__(self):
        return hash(self.x)

    def __eq__(self, o):
        return self.x == o.x

    def __format__(self, spec):
        return "<" + spec + ">"


class Loud(Vec):
    def __radd__(self, o):
        return "loud"

    def __add__(self, o):
        return "quiet"


class Right:
    def __radd__(self, o):
        return ("right", type(o).__name__)


class Num(int):
    pass


def add(a, b):
    return a + b


def add_all(pairs):
    out = []
    for a, b in pairs:
        try:
            v = a + b
        except TypeError as e:
            v = str(e)
        out.append(v.x if type(v) is Vec else v)
    return out


def one(f, xs):
    out = []
    for x in xs:
        out.append(f(x))
    return out


class Sites(unittest.TestCase):
    def test_a_settled_site_meets_others(self):
        v = Vec(3)
        for _ in range(400):
            self.assertEqual(add(v, v).x, 6)
        for _ in range(30):
            self.assertEqual(add(1, 2), 3)
            self.assertEqual(add("a", "b"), "ab")
            self.assertEqual(add([1], [2]), [1, 2])
            self.assertEqual(add(v, 4).x, 7)
            self.assertEqual(add(Num(3), Num(4)), 7)
            self.assertEqual(add(Num(3), 4), 7)
            self.assertEqual(add(decimal.Decimal(1), decimal.Decimal(2)), 3)
            self.assertEqual(add(decimal.Decimal(1), 2), 3)
            self.assertEqual(add(v, Loud(1)), "loud")
            self.assertEqual(add(Loud(1), v), "quiet")
            self.assertEqual(add(v, Right()), ("right", "Vec"))
            self.assertEqual(add(1, Right()), ("right", "int"))
            self.assertEqual(add(v, v).x, 6)
            with self.assertRaisesRegex(TypeError, "'Vec' and 'str'"):
                add(v, "s")
            with self.assertRaisesRegex(TypeError, "'int' and 'Vec'"):
                add(1, v)

    def test_a_mixed_run(self):
        v, w = Vec(1), Vec(2)
        pairs = [(v, w), (1, 2), (v, 5), (v, Right()), ("a", "b"), (v, "s"),
                 (Num(1), Num(2)), (v, Loud(0)), (2.5, 1), (v, v)]
        want = [3, 3, 6, ("right", "Vec"), "ab",
                "unsupported operand type(s) for +: 'Vec' and 'str'",
                3, "loud", 3.5, 2]
        for _ in range(100):
            self.assertEqual(add_all(pairs), want)

    def test_the_class_changes(self):
        class C:
            def __add__(self, o):
                return "first"

        def f(a, b):
            return a + b

        c = C()
        for _ in range(400):
            self.assertEqual(f(c, c), "first")
        C.__add__ = lambda self, o: "second"
        for _ in range(100):
            self.assertEqual(f(c, c), "second")
        C.__add__ = None
        with self.assertRaises(TypeError):
            f(c, c)
        del C.__add__
        with self.assertRaises(TypeError):
            f(c, c)
        C.__add__ = lambda self, o: "third"
        self.assertEqual(f(c, c), "third")

    def test_in_place(self):
        class Acc:
            def __init__(self):
                self.n = 0

            def __iadd__(self, o):
                self.n += o
                return self

        def run(x, n):
            for i in range(n):
                x += i
            return x

        a = Acc()
        self.assertIs(run(a, 300), a)
        self.assertEqual(a.n, sum(range(300)))
        self.assertEqual(run(0, 300), sum(range(300)))
        self.assertEqual(run(Vec(1), 300).x, 1 + sum(range(300)))
        self.assertEqual(run(0.5, 4), 6.5)

    def test_text_grown_in_place_after_instances(self):
        def run(x, y, n):
            for _ in range(n):
                x = x + y
            return x

        self.assertEqual(run(Vec(0), Vec(1), 300).x, 300)
        self.assertEqual(run("", "ab", 300), "ab" * 300)
        self.assertEqual(run(Vec(0), Vec(1), 300).x, 300)

    def test_one_argument_built_ins(self):
        vs = [Vec(i) for i in range(5)]
        for _ in range(100):
            self.assertEqual(one(abs, vs), [0, 1, 2, 3, 4])
            self.assertEqual(one(len, vs), [0, 1, 2, 3, 4])
            self.assertEqual(one(hash, vs), [0, 1, 2, 3, 4])
            self.assertEqual(one(repr, vs)[4], "Vec(4)")
            self.assertEqual(one(format, vs), ["<>"] * 5)

    def test_one_argument_sites_that_change(self):
        def absolute(x):
            return abs(x)

        def length(x):
            return len(x)

        def text(x):
            return repr(x)

        def hashed(x):
            return hash(x)

        v = Vec(-3)
        w = Vec(3)
        for _ in range(400):
            self.assertEqual((absolute(v), length(w), text(w), hashed(w)),
                             (3, 3, "Vec(3)", 3))
        for _ in range(30):
            self.assertEqual((absolute(-2), absolute(-2.5), absolute(Num(-4))), (2, 2.5, 4))
            self.assertEqual((length("abc"), length([1]), length({})), (3, 1, 0))
            self.assertEqual((text(1), text("a"), text(Num(4))), ("1", "'a'", "4"))
            self.assertEqual((hashed(7), hashed("a")), (7, hash("a")))
            self.assertEqual((absolute(w), length(w), text(w), hashed(w)),
                             (3, 3, "Vec(3)", 3))
            self.assertEqual(absolute(decimal.Decimal(-2)), 2)
            with self.assertRaises(TypeError):
                absolute("a")
            with self.assertRaises(TypeError):
                length(3)
            with self.assertRaises(ValueError):
                length(v)
            with self.assertRaises(TypeError):
                hashed([])
        with self.assertRaises(TypeError):
            absolute(object())

    def test_a_method_that_raises(self):
        class Bad:
            on = False

            def __add__(self, o):
                if self.on:
                    raise KeyError("add")
                return 1

            def __len__(self):
                if self.on:
                    raise KeyError("len")
                return 2

        def f(b):
            return b + b, len(b)

        b = Bad()
        for _ in range(400):
            self.assertEqual(f(b), (1, 2))
        b.on = True
        for _ in range(50):
            with self.assertRaises(KeyError) as cm:
                f(b)
            self.assertEqual(cm.exception.args, ("add",))
        Bad.__add__ = lambda self, o: 3
        with self.assertRaises(KeyError) as cm:
            f(b)
        self.assertEqual(cm.exception.args, ("len",))

    def test_operands_are_let_go(self):
        v = Vec(1)
        before = sys.getrefcount(v)
        for _ in range(500):
            add(v, v)
            abs(v)
            len(v)
        self.assertEqual(sys.getrefcount(v), before)

    def test_leaf_methods_that_build(self):
        class P:
            __slots__ = ("x", "y")

            def __init__(self, x, y):
                self.x = x
                self.y = y

            def __add__(self, o):
                return P(self.x + o.x, self.y + o.y)

            def __neg__(self):
                return P(-self.x, -self.y)

        def total(ps):
            t = P(0, 0.0)
            for p in ps:
                t = t + p
            return t.x, t.y

        ps = [P(i, i * 0.5) for i in range(200)]
        for _ in range(10):
            self.assertEqual(total(ps), (19900, 9950.0))
        with self.assertRaises(AttributeError):
            total(ps + [Vec(1)])
        self.assertEqual((-ps[3]).x, -3)


if __name__ == "__main__":
    unittest.main()
