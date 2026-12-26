"""List and dict subclasses built in hot loops: a list subclass with no
constructor of its own, list.__init__ and dict.__init__ reached through
super().__init__(*args, **kw), store-only __init__ methods on container
subclasses, and super() sites that resolve to a class method."""

import unittest

N = 3000


class Plain(list):
    pass


class TokenList(list):
    kind = None

    def __init__(self, *args, **kw):
        super().__init__(*args, **kw)
        self.defects = []


class Phrase(TokenList):
    kind = "phrase"


class AttrDict(dict):
    def __init__(self, *args, **kw):
        super().__init__(*args, **kw)
        self.extra = 1


class Stored(list):
    def __init__(self, tag):
        self.tag = tag
        self.notes = []


class StoredDict(dict):
    def __init__(self, a, b=2):
        self.a = a
        self.b = b


class Slotted(list):
    __slots__ = ("tag",)

    def __init__(self, tag):
        self.tag = tag


class Noisy:
    died = 0

    def __del__(self):
        Noisy.died += 1


def gen(n):
    for i in range(n):
        yield i


class PlainListSubclassTest(unittest.TestCase):
    def test_sources(self):
        s = "a"
        for i in range(N):
            x = Plain([s, i])
            t = Plain((i, s))
            g = Plain(gen(2))
            c = Plain("ab")
            d = Plain({"k": i})
        self.assertEqual(x, ["a", N - 1])
        self.assertIs(type(x), Plain)
        self.assertEqual(t, [N - 1, "a"])
        self.assertEqual(g, [0, 1])
        self.assertEqual(c, ["a", "b"])
        self.assertEqual(d, ["k"])

    def test_copy_is_independent(self):
        src = [1, 2]
        for i in range(N):
            x = Plain(src)
        x.append(3)
        self.assertEqual(src, [1, 2])
        self.assertEqual(x, [1, 2, 3])

    def test_errors(self):
        for i in range(N):
            with self.assertRaises(TypeError):
                Plain(1)
        with self.assertRaises(TypeError):
            Plain(iterable=[1])
        with self.assertRaises(TypeError):
            Plain([1], [2])

    def test_iterator_raises(self):
        def bad():
            yield 1
            raise ValueError("boom")

        for i in range(200):
            with self.assertRaises(ValueError):
                Plain(bad())


class SuperInitTest(unittest.TestCase):
    def test_empty(self):
        for i in range(N):
            x = Phrase()
            x.append(i)
        self.assertEqual(x, [N - 1])
        self.assertEqual(x.defects, [])
        self.assertEqual(x.kind, "phrase")

    def test_seeded(self):
        s = "a"
        for i in range(N):
            x = Phrase([s, i])
            y = Phrase((i,))
            z = Phrase(gen(3))
        self.assertEqual(x, ["a", N - 1])
        self.assertEqual(y, [N - 1])
        self.assertEqual(z, [0, 1, 2])

    def test_reinit_replaces(self):
        for i in range(N):
            x = Phrase([1, 2, 3])
            list.__init__(x, [i])
            y = Phrase([4, 5])
            y.__init__()
            z = [7, 8]
            list.__init__(z, z)
        self.assertEqual(x, [N - 1])
        self.assertEqual(y, [])
        self.assertEqual(z, [])

    def test_reinit_with_finalizers(self):
        Noisy.died = 0
        for i in range(100):
            x = Phrase([Noisy(), Noisy()])
            x.__init__()
            self.assertEqual(x, [])
        self.assertEqual(Noisy.died, 200)

    def test_bad_arguments(self):
        for i in range(200):
            with self.assertRaises(TypeError):
                Phrase(1)
            with self.assertRaises(TypeError):
                Phrase([1], [2])

    def test_dict_subclass(self):
        for i in range(N):
            d = AttrDict()
            d["k"] = i
            e = AttrDict({"a": 1}, b=i)
            f = AttrDict([("x", i)])
        self.assertEqual(d, {"k": N - 1})
        self.assertEqual(d.extra, 1)
        self.assertEqual(e, {"a": 1, "b": N - 1})
        self.assertEqual(f, {"x": N - 1})

    def test_dict_reinit_keeps_items(self):
        for i in range(N):
            d = AttrDict(a=1)
            d.__init__()
            dict.__init__(d)
        self.assertEqual(d, {"a": 1})


class StoreOnlyInitTest(unittest.TestCase):
    def test_list_subclass(self):
        for i in range(N):
            x = Stored(i)
            x.append(i)
        self.assertEqual(x, [N - 1])
        self.assertEqual(x.tag, N - 1)
        self.assertEqual(x.notes, [])
        self.assertIsInstance(x, list)
        self.assertEqual(len(x), 1)

    def test_instances_are_distinct(self):
        made = [Stored(i) for i in range(N)]
        made[0].append("z")
        made[0].notes.append("n")
        self.assertEqual(made[1], [])
        self.assertEqual(made[1].notes, [])
        self.assertEqual(made[0], ["z"])

    def test_dict_subclass(self):
        for i in range(N):
            d = StoredDict(i)
            d["k"] = i
            e = StoredDict(1, b=i)
        self.assertEqual(d, {"k": N - 1})
        self.assertEqual((d.a, d.b), (N - 1, 2))
        self.assertEqual(e, {})
        self.assertEqual(e.b, N - 1)
        self.assertEqual(vars(d), {"a": N - 1, "b": 2})

    def test_slots(self):
        for i in range(N):
            x = Slotted(i)
        self.assertEqual(x.tag, N - 1)
        self.assertEqual(x, [])
        self.assertFalse(hasattr(x, "__dict__"))

    def test_init_rebound(self):
        class R(list):
            def __init__(self, a):
                self.a = a

        for i in range(N):
            x = R(i)
            if i == N // 2:
                def init(self, a):
                    self.a = -a
                    self.append(a)
                R.__init__ = init
        self.assertEqual(x.a, -(N - 1))
        self.assertEqual(x, [N - 1])


class SuperClassMethodTest(unittest.TestCase):
    def test_class_method_binds_class(self):
        class A:
            @classmethod
            def make(cls):
                return cls

        class B(A):
            def call(self):
                return super().make()

            def load(self):
                m = super().make
                return m()

        b = B()
        bad = 0
        for i in range(N):
            if b.call() is not B:
                bad += 1
            if b.load() is not B:
                bad += 1
        self.assertEqual(bad, 0)

    def test_instance_method_still_binds_instance(self):
        class A:
            def who(self):
                return self

        class B(A):
            def call(self):
                return super().who()

        b = B()
        for i in range(N):
            r = b.call()
        self.assertIs(r, b)


if __name__ == "__main__":
    unittest.main()
