"""Reads, from compiled code, of every dunder `type` and `object` define,
off `type`, `object`, plain and builtin classes, a metaclass and a class
with its own entries, give what `getattr` gives, and calls through them
behave."""

import unittest


class Plain:
    pass


class Own:
    def __init__(self, v=0):
        self.v = v

    def __repr__(self):
        return "Own(%d)" % self.v

    def __call__(self):
        return self.v


class Meta(type):
    pass


class WithMeta(metaclass=Meta):
    pass


RECEIVERS = [type, object, Plain, Own, Meta, WithMeta, int, list, dict, str]
NAMES = sorted(n for n in set(dir(type)) | set(dir(object)) if n.startswith("__"))


def same(a, b):
    if a is b:
        return True
    if a == b:
        return True
    # A builtin made at each read: the same name and receiver.
    if type(a) is type(b) and type(a).__name__ == "builtin_function_or_method":
        return a.__name__ == b.__name__ and getattr(a, "__self__", None) is getattr(
            b, "__self__", None
        )
    # A bound method made at each read: the same function and receiver.
    return (
        getattr(a, "__self__", None) is getattr(b, "__self__", None)
        and getattr(a, "__func__", a) == getattr(b, "__func__", b)
        and type(a) is type(b)
    )


class TypeMethodReadTests(unittest.TestCase):
    def test_every_dunder(self):
        for name in NAMES:
            read = eval("lambda c: c.%s" % name)
            for cls in RECEIVERS:
                try:
                    want = getattr(cls, name)
                except AttributeError:
                    for _ in range(300):
                        with self.assertRaises(AttributeError):
                            read(cls)
                    continue
                for _ in range(300):
                    got = read(cls)
                self.assertTrue(same(got, want), (cls, name, got, want))

    def test_calls_through_reads(self):
        def build(n):
            out = []
            for i in range(n):
                out.append(type.__call__(Own, i))
            return out

        objs = build(3000)
        self.assertEqual(objs[5].v, 5)

        def init_again(n):
            o = Own()
            for i in range(n):
                Own.__init__(o, i)
                object.__setattr__(o, "w", i)
            return o

        o = init_again(3000)
        self.assertEqual((o.v, o.w), (2999, 2999))

        def reprs(n):
            s = ""
            for i in range(n):
                s = object.__repr__(Plain())[:15] + Own.__repr__(Own(i))
            return s

        self.assertTrue(reprs(3000).endswith("Own(2999)"))

    def test_replaced_entries(self):
        class C:
            pass

        read = lambda: C.__init__
        for _ in range(3000):
            self.assertIs(read(), object.__init__)

        def init(self):
            pass

        C.__init__ = init
        self.assertIs(read(), init)
        del C.__init__
        self.assertIs(read(), object.__init__)

        read_call = lambda: C.__call__
        for _ in range(3000):
            got = read_call()
        self.assertEqual(got, type.__call__.__get__(C))
        C.__call__ = len
        self.assertIs(read_call(), len)

    def test_init_subclass_binds(self):
        seen = []

        class Base:
            pass

        def make(n):
            for i in range(n):
                hook = Base.__init_subclass__
            return hook

        hook = make(3000)
        self.assertIs(hook.__self__, Base)
        hook()
        self.assertEqual(seen, [])


class ClassDictReadTests(unittest.TestCase):
    def test_class_dict(self):
        class C:
            a = 1

        def read(n):
            out = None
            for _ in range(n):
                out = (C.__dict__["a"], "a" in C.__dict__, len(C.__dict__))
            return out

        self.assertEqual(read(3000), (1, True, len(vars(C))))
        C.b = 2
        self.assertEqual(C.__dict__["b"], 2)
        self.assertEqual(read(10)[2], len(vars(C)))
        del C.a
        with self.assertRaises(KeyError):
            read(1)
        with self.assertRaises(TypeError):
            C.__dict__["x"] = 1

    def test_metaclass_getattribute(self):
        class Meta(type):
            def __getattribute__(cls, name):
                if name == "__dict__":
                    return {"meta": True}
                return super().__getattribute__(name)

        class C(metaclass=Meta):
            pass

        def read(n):
            for _ in range(n):
                v = C.__dict__
            return v

        self.assertEqual(read(3000), {"meta": True})

    def test_proxy_subscripts(self):
        import types

        d = {1: "one"}
        p = types.MappingProxyType(d)

        def read(n, k):
            for _ in range(n):
                v = p[k]
            return v

        self.assertEqual(read(3000, 1), "one")
        d[2] = "two"
        self.assertEqual(read(10, 2), "two")
        with self.assertRaises(KeyError):
            read(1, 3)
        self.assertEqual(read(10, 1.0), "one")

        class D(dict):
            def __missing__(self, k):
                return ("missing", k)

        q = types.MappingProxyType(D(a=1))

        def read_q(n, k):
            for _ in range(n):
                v = q[k]
            return v

        self.assertEqual(read_q(3000, "a"), 1)
        self.assertEqual(read_q(10, "zz"), ("missing", "zz"))


if __name__ == "__main__":
    unittest.main()
