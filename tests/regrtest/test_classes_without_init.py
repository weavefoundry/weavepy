"""Instances of classes with neither __init__ nor __new__, made in compiled
loops and given their attributes afterwards."""
import copy
import gc
import pickle
import unittest
import weakref


class Bag:
    pass


class Child(Bag):
    kind = "child"


class Slots:
    __slots__ = ("a", "b")


class SlotsAndDict(Slots):
    pass


class Late:
    pass


class Loud:
    count = 0

    def __del__(self):
        Loud.count += 1


class Meta(type):
    pass


class WithMeta(metaclass=Meta):
    pass


class CallMeta(type):
    made = 0

    def __call__(cls, *args):
        CallMeta.made += 1
        return super().__call__(*args)


class WithCallMeta(metaclass=CallMeta):
    pass


def one(cls, n):
    for i in range(n):
        a = cls()
    return a


def fill(cls, n):
    total = 0
    for i in range(n):
        a = cls()
        a.x = i
        a.y = a.x + 1
        total += a.y
    return total


def keep(cls, n):
    out = []
    for i in range(n):
        a = cls()
        a.x = i
        if i % 3 == 0:
            a.y = str(i)
        out.append(a)
    return out


def bare_after_full(cls, n):
    # (No value of the one before may show in the next.)
    bad = 0
    for i in range(n):
        a = cls()
        if vars(a) if i % 100 == 0 else hasattr(a, "x"):
            bad += 1
        a.x = [i]
        a.y = a
        a.y = None
    return bad


class WithoutInit(unittest.TestCase):
    N = 6000

    def test_plain(self):
        for cls in (Bag, Child, WithMeta, SlotsAndDict):
            self.assertIs(type(one(cls, self.N)), cls)
            self.assertEqual(fill(cls, self.N), sum(range(1, self.N + 1)))
            self.assertEqual(bare_after_full(cls, self.N), 0)
            got = keep(cls, self.N)
            self.assertEqual([a.x for a in got], list(range(self.N)))
            self.assertEqual(vars(got[1]), {"x": 1})
            self.assertEqual(vars(got[3]), {"x": 3, "y": "3"})

    def test_slots(self):
        def run(n):
            bad = 0
            for i in range(n):
                s = Slots()
                if hasattr(s, "a") or hasattr(s, "b"):
                    bad += 1
                s.a = i
                if i % 2:
                    s.b = [s.a]
            return bad, s

        bad, s = run(self.N)
        self.assertEqual(bad, 0)
        self.assertEqual((s.a, s.b), (self.N - 1, [self.N - 1]))

    def test_arguments(self):
        def call(cls, n, *args):
            for _ in range(n):
                cls()
            return cls(*args)

        for cls in (Bag, Slots, WithMeta):
            with self.assertRaisesRegex(TypeError, "takes no arguments"):
                call(cls, self.N, 1)
            with self.assertRaises(TypeError):
                cls(k=1)

    def test_an_init_appears(self):
        def make(n):
            for i in range(n):
                a = Late()
                a.x = i
            return a

        self.assertEqual(vars(make(self.N)), {"x": self.N - 1})

        def init(self):
            self.x = self.z = "init"

        Late.__init__ = init
        self.assertEqual(vars(make(50)), {"x": 49, "z": "init"})
        del Late.__init__
        self.assertEqual(vars(make(50)), {"x": 49})
        Late.__new__ = lambda cls: "new"
        self.assertEqual(Late(), "new")
        Late.__new__ = object.__new__
        self.assertEqual(vars(make(50)), {"x": 49})

        seen = []
        Late.__setattr__ = lambda self, k, v: seen.append((k, v))
        make(20)
        self.assertEqual(seen, [("x", i) for i in range(20)])

    def test_finalizers(self):
        before = Loud.count
        one(Loud, self.N)
        self.assertEqual(Loud.count - before, self.N)

        # A finalizer that the class gets later runs too.
        class Quiet:
            pass

        fill(Quiet, self.N)
        gone = []
        Quiet.__del__ = lambda self: gone.append(self.x)
        fill(Quiet, 100)
        self.assertEqual(gone, list(range(100)))

    def test_metaclass_call(self):
        before = CallMeta.made
        one(WithCallMeta, self.N)
        self.assertEqual(CallMeta.made - before, self.N)

    def test_identity_and_weakrefs(self):
        def run(n):
            wrong = 0
            for i in range(n):
                a = Bag()
                a.x = i
                r = weakref.ref(a)
                b = Bag()
                b.x = a
                if r() is not a or a is b or hash(a) != object.__hash__(a):
                    wrong += 1
                del a, b
                if r() is not None:
                    wrong += 1
            return wrong

        self.assertEqual(run(self.N), 0)

    def test_as_keys(self):
        def run(n):
            table = {}
            for i in range(n):
                a = Bag()
                a.x = i
                table[a] = i
                if i % 2:
                    del table[a]
            return table

        table = run(self.N)
        self.assertEqual(len(table), self.N // 2)
        self.assertTrue(all(k.x == v for k, v in table.items()))

    def test_cycles(self):
        def run(n):
            marks = []
            for i in range(n):
                a = Bag()
                b = Bag()
                a.o = b
                b.o = a
                if i % 50 == 0:
                    marks.append(weakref.ref(a))
            return marks

        marks = run(self.N)
        gc.collect()
        self.assertFalse(any(m() is not None for m in marks))

        def many(n):
            for i in range(n):
                a = Bag()
                a.a = a.b = a.c = a.d = a.e = a.f = a
                a.s = Slots()
                a.s.a = a
            return a

        a = many(self.N)
        gc.collect()
        self.assertIs(a.s.a.f, a)

    def test_copies(self):
        a = keep(Bag, 10)[3]
        self.assertEqual(vars(copy.copy(a)), vars(a))
        self.assertEqual(vars(copy.deepcopy(a)), vars(a))
        self.assertEqual(vars(pickle.loads(pickle.dumps(a))), vars(a))

    def test_classes_come_and_go(self):
        def run(cls, n):
            for i in range(n):
                a = cls()
                a.x = i
            return a.x

        marks = []
        for k in range(30):
            cls = type("Made%d" % k, (Bag,), {"k": k})
            self.assertEqual(run(cls, 200), 199)
            marks.append(weakref.ref(cls))
        del cls
        gc.collect()
        self.assertFalse(any(m() is not None for m in marks))


if __name__ == "__main__":
    unittest.main()
