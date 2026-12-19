"""Attribute reads in an inlined callee over instances of several classes:
a class's value (a tuple, a string, a number) and a plain method read
without a call (`f = o.m`), over two classes and over more than a site's
own entries hold. Each gives what a fresh lookup gives, before and after
a class value changes, an instance shadows it, a property or a
`__getattribute__` arrives, and a method is replaced or wrapped."""
import unittest

ROUNDS = 3000


def make(k, **extra):
    out = []
    for i in range(k):
        ns = {"fields": ("x",) * i, "name": "n%d" % i, "num": i,
              "m": lambda self, i=i: ("m", i)}
        ns.update(extra)
        out.append(type("C%d" % i, (), ns)())
    return out


def fields(objs):
    return [o.fields for o in objs]


def scalars(objs):
    return [(o.name, o.num) for o in objs]


def methods(objs):
    return [o.m for o in objs]


def through(objs):
    # A receiver on the stack rather than in a local.
    return [same(o).m for o in objs]


def same(o):
    return o


def warm(f, objs):
    # The loop calls `f` from a hot loop: compiled code runs it in place.
    r = None
    for _ in range(ROUNDS):
        r = f(objs)
    return r


class ClassValues(unittest.TestCase):
    def check(self, k):
        objs = make(k)
        self.assertEqual(warm(fields, objs), [("x",) * i for i in range(k)])
        self.assertEqual(warm(scalars, objs), [("n%d" % i, i) for i in range(k)])
        # A class value replaced, and one removed (the read then raises).
        type(objs[0]).fields = ("y",)
        self.assertEqual(warm(fields, objs)[0], ("y",))
        del type(objs[-1]).fields
        with self.assertRaises(AttributeError):
            warm(fields, objs)
        type(objs[-1]).fields = "back"
        self.assertEqual(warm(fields, objs)[-1], "back")
        # An instance shadows its class's value.
        objs[1].fields = "own"
        self.assertEqual(warm(fields, objs)[1], "own")
        del objs[1].fields
        self.assertEqual(warm(fields, objs)[1], type(objs[1]).fields)
        # A property on one class wins over its value.
        type(objs[0]).fields = property(lambda self: "prop")
        self.assertEqual(warm(fields, objs)[0], "prop")

    def test_two_classes(self):
        self.check(2)

    def test_more_classes_than_entries(self):
        self.check(12)

    def test_getattribute_installed_late(self):
        objs = make(12)
        warm(scalars, objs)
        type(objs[3]).__getattribute__ = lambda self, n: "hooked"
        got = warm(scalars, objs)
        self.assertEqual(got[3], ("hooked", "hooked"))
        self.assertEqual(got[4], ("n4", 4))

    def test_inherited_value_changes_in_the_base(self):
        class Base:
            fields = ("base",)
        objs = [type("D%d" % i, (Base,), {})() for i in range(12)]
        self.assertEqual(warm(fields, objs), [("base",)] * 12)
        Base.fields = ("moved",)
        self.assertEqual(warm(fields, objs), [("moved",)] * 12)


class BoundMethods(unittest.TestCase):
    def check(self, read, k):
        objs = make(k)
        got = warm(read, objs)
        for i, (o, f) in enumerate(zip(objs, got)):
            self.assertIs(f.__self__, o)
            self.assertIs(f.__func__, type(o).__dict__["m"])
            self.assertEqual(f(), ("m", i))
        # An instance shadows the method with its own callable.
        objs[1].m = lambda: "own"
        self.assertEqual(warm(read, objs)[1](), "own")
        del objs[1].m
        self.assertEqual(warm(read, objs)[1](), ("m", 1))
        # The class's method replaced, and wrapped.
        type(objs[0]).m = lambda self: "new"
        self.assertEqual(warm(read, objs)[0](), "new")
        type(objs[0]).m = classmethod(lambda cls: cls.__name__)
        type(objs[-1]).m = staticmethod(lambda: "static")
        got = warm(read, objs)
        self.assertEqual(got[0](), "C0")
        self.assertEqual(got[-1](), "static")
        # A data descriptor wins over the instance and the class.
        type(objs[0]).m = property(lambda self: "prop")
        self.assertEqual(warm(read, objs)[0], "prop")

    def test_two_classes(self):
        self.check(methods, 2)

    def test_more_classes_than_entries(self):
        self.check(methods, 12)

    def test_a_receiver_on_the_stack(self):
        self.check(through, 12)

    def test_bound_methods_compare_and_hash(self):
        objs = make(12)
        a, b = warm(methods, objs), warm(methods, objs)
        self.assertEqual(a, b)
        self.assertEqual([hash(f) for f in a], [hash(f) for f in b])
        self.assertNotEqual(a[0], a[1])


if __name__ == "__main__":
    unittest.main()
