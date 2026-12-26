"""Classes whose __init__ has a closure over its own locals, built in hot
loops, and class attributes of the rarer kinds read through instances."""

import itertools
import sys
import types
import unittest

ROUNDS = 3000


class Scaled:
    def __init__(self, xs, k=2, *rest, label="n", **extra):
        self.xs = [x * k for x in xs]
        self.add = lambda v: v + k
        self.rest = rest
        self.label = label
        self.extra = extra

        def bump():
            nonlocal k
            k += 1
            return k

        self.bump = bump


class SelfCell:
    def __init__(self, v):
        self.v = v
        self.get = lambda: self.v


class Failure(Exception):
    def __init__(self, code, detail=None):
        super().__init__(code)
        self.describe = lambda: (code, detail)


def outer(tag):
    class Inner:
        def __init__(self, a, b=5):
            self.both = lambda: (tag, a, b)

    return Inner


class Raises:
    def __init__(self, n):
        self.f = lambda: n
        if n % 7 == 0:
            raise ValueError(n)


class NotNone:
    def __init__(self, n):
        self.f = lambda: n
        if n < 0:
            return n


class Depth:
    def __init__(self, n):
        self.child = Depth(n - 1) if n else None
        self.n = lambda: n


class ClosureInitTest(unittest.TestCase):
    def test_positional(self):
        for i in range(ROUNDS):
            s = Scaled([1, i])
            self.assertEqual(s.xs, [2, 2 * i])
            self.assertEqual((s.add(1), s.rest, s.label, s.extra), (3, (), "n", {}))
            self.assertEqual((s.bump(), s.bump(), s.add(1)), (3, 4, 5))
            t = Scaled((i,), 3, 4, 5)
            self.assertEqual((t.xs, t.add(1), t.rest), ([3 * i], 4, (4, 5)))

    def test_keywords(self):
        for i in range(ROUNDS):
            s = Scaled([i], k=4, label="z", other=i)
            self.assertEqual(s.xs, [4 * i])
            self.assertEqual((s.add(0), s.label, s.extra), (4, "z", {"other": i}))
            s = Scaled(k=1, xs=[i])
            self.assertEqual((s.xs, s.add(0)), ([i], 1))

    def test_spreads(self):
        kw = {"k": 5, "label": "s"}
        args = ([1, 2], 7)
        for i in range(ROUNDS):
            s = Scaled(*args)
            self.assertEqual((s.xs, s.add(0)), ([7, 14], 7))
            s = Scaled([i], **kw)
            self.assertEqual((s.xs, s.add(0), s.label), ([5 * i], 5, "s"))
            s = Scaled(*([i],), **kw)
            self.assertEqual((s.xs, s.bump()), ([5 * i], 6))

    def test_self_in_a_cell(self):
        for i in range(ROUNDS):
            s = SelfCell(i)
            self.assertEqual(s.get(), i)
            s.v = -i
            self.assertEqual(s.get(), -i)

    def test_free_and_own_cells(self):
        one, two = outer("one"), outer("two")
        for i in range(ROUNDS):
            self.assertEqual(one(i).both(), ("one", i, 5))
            self.assertEqual(two(i, b=i).both(), ("two", i, i))

    def test_exceptions(self):
        for i in range(ROUNDS):
            try:
                raise Failure(i, detail="d")
            except Failure as e:
                self.assertEqual((e.args, e.describe()), ((i,), (i, "d")))
            e = Failure(i)
            self.assertEqual((e.args, e.describe()), ((i,), (i, None)))

    def test_raising(self):
        seen = 0
        for i in range(ROUNDS):
            try:
                self.assertEqual(Raises(i).f(), i)
            except ValueError as e:
                self.assertEqual(e.args, (i,))
                self.assertEqual(e.__traceback__.tb_next.tb_frame.f_code.co_name, "__init__")
                self.assertEqual(e.__traceback__.tb_next.tb_frame.f_locals["n"], i)
                seen += 1
        self.assertEqual(seen, len(range(0, ROUNDS, 7)))

    def test_return_value(self):
        for i in range(ROUNDS):
            self.assertEqual(NotNone(i).f(), i)
        for i in range(20):
            with self.assertRaises(TypeError):
                NotNone(-1)

    def test_too_few_arguments(self):
        for i in range(ROUNDS):
            SelfCell(i)
        for i in range(20):
            with self.assertRaises(TypeError):
                SelfCell()
            with self.assertRaises(TypeError):
                SelfCell(1, 2)

    def test_recursive(self):
        for i in range(ROUNDS // 10):
            d, n = Depth(6), 6
            while d is not None:
                self.assertEqual(d.n(), n)
                d, n = d.child, n - 1

    def test_replaced_init(self):
        class C:
            def __init__(self, a):
                self.f = lambda: a

        for i in range(ROUNDS):
            self.assertEqual(C(i).f(), i)

        def init(self, a):
            self.f = lambda: -a

        C.__init__ = init
        for i in range(ROUNDS):
            self.assertEqual(C(i).f(), -i)


def gen():
    while True:
        yield 1


class Bound:
    def m(self):
        return id(self)


class Kinds:
    counter = itertools.count()
    steps = iter([1, 2])
    mapped = map(abs, [-1])
    g = gen()
    r = range(3)
    s = slice(1, 2)
    z = 1j
    ba = bytearray(b"x")
    proxy = types.MappingProxyType({"a": 1})
    view = {1: 2}.items()
    code = gen.__code__
    bound = Bound().m
    native = [].append


class Sub(Kinds):
    pass


class Slotted(Kinds):
    __slots__ = ("own",)


NAMES = [n for n in vars(Kinds) if not n.startswith("_")]


def readers():
    out = []
    for name in NAMES:
        ns = {}
        exec("def read(x):\n    return x.%s\n" % name, ns)
        out.append((name, ns["read"]))
    return out


class ClassValueTest(unittest.TestCase):
    def test_reads(self):
        for name, read in readers():
            want = vars(Kinds)[name]
            for x in (Kinds, Kinds(), Sub, Sub(), Slotted()):
                for _ in range(ROUNDS // 5):
                    self.assertIs(read(x), want)

    def test_shadowed_and_replaced(self):
        for name, read in readers():
            old = vars(Kinds)[name]
            x = Sub()
            for _ in range(ROUNDS // 5):
                self.assertIs(read(x), old)
            setattr(x, name, 5)
            self.assertEqual(read(x), 5)
            delattr(x, name)
            self.assertIs(read(x), old)
            setattr(Sub, name, name)
            for _ in range(300):
                self.assertIs(read(x), name)
            delattr(Sub, name)
            self.assertIs(read(x), old)
            try:
                setattr(Kinds, name, None)
                for _ in range(300):
                    self.assertIsNone(read(x))
                delattr(Kinds, name)
                with self.assertRaises(AttributeError):
                    read(x)
            finally:
                setattr(Kinds, name, old)
            self.assertIs(read(x), old)

    def test_iterators_advance(self):
        class C:
            ids = itertools.count(10)

            def __init__(self):
                self.id = next(self.ids)

        self.assertEqual([C().id for _ in range(ROUNDS)], list(range(10, 10 + ROUNDS)))

    def test_bound_method_reads(self):
        x = Sub()
        want = x.bound()
        for _ in range(ROUNDS):
            self.assertEqual(x.bound(), want)

    def test_unbound_builtins_and_functions_still_bind(self):
        class C:
            f = lambda self: self
            n = len

            def __len__(self):
                return 3

        c = C()
        for _ in range(ROUNDS):
            self.assertIs(c.f(), c)
            self.assertEqual(c.n([1]), 1)


class SmallLaneTest(unittest.TestCase):
    def test_globals(self):
        ns = {"seen": []}
        exec("def f():\n    globals()['k'] = globals().get('k', 0) + 1\n    return globals()\n", ns)
        for _ in range(ROUNDS):
            self.assertIs(ns["f"](), ns)
            self.assertIs(globals(), sys.modules[__name__].__dict__)
        self.assertEqual(ns["k"], ROUNDS)

    def test_complex_equality(self):
        nan = float("nan")
        pairs = [
            (1 + 0j, 1, True), (1 + 0j, 1.0, True), (1 + 0j, True, True),
            (1 + 2j, 1, False), (1j, 1j, True), (0j, -0.0, True), (0j, False, True),
            (complex(nan, 0), nan, False), (2 + 0j, 3, False),
            (complex(2.0 ** 53, 0), 2 ** 53 + 1, False), (1j, "x", False), (1j, None, False),
        ]
        for _ in range(ROUNDS // 5):
            for a, b, want in pairs:
                self.assertIs(a == b, want)
                self.assertIs(b == a, want)
                self.assertIs(a != b, not want)
        for _ in range(50):
            with self.assertRaises(TypeError):
                1j < 2

    def test_range_equality(self):
        big = 2 ** 70
        pairs = [
            (range(3), range(3), True), (range(0), range(5, 5), True),
            (range(0, 3, 2), range(0, 4, 2), True), (range(3), range(4), False),
            (range(1, 2), range(1, 9, 100), True), (range(big, big + 1), range(big, big + 1), True),
            (range(big), range(big + 1), False), (range(2), [0, 1], False),
        ]
        for _ in range(ROUNDS // 5):
            for a, b, want in pairs:
                self.assertIs(a == b, want)
                self.assertIs(a != b, not want)

    def test_memoryview_members(self):
        def read(m):
            return m.nbytes, m.itemsize, m.ndim, m.readonly, m.format

        a, b = memoryview(b"hello"), memoryview(bytearray(8)).cast("i")
        for _ in range(ROUNDS):
            self.assertEqual(read(a), (5, 1, 1, True, "B"))
            self.assertEqual(read(b), (8, 4, 1, False, "i"))
        b.release()
        for _ in range(50):
            with self.assertRaises(ValueError):
                read(b)
            with self.assertRaises(AttributeError):
                a.nothing

    def test_frozenset_hash(self):
        calls = []

        class Key:
            def __hash__(self):
                calls.append(1)
                return 7

        plain, held = frozenset([1, 2]), frozenset([Key()])
        want = hash(frozenset([2, 1]))
        for _ in range(ROUNDS):
            self.assertEqual(hash(plain), want)
            hash(held)
        self.assertLessEqual(len(calls), 2)

    def test_containers_of_a_proxy(self):
        d = {"a": 1, "b": 2}
        p = types.MappingProxyType(d)
        for i in range(ROUNDS):
            self.assertEqual(list(p), ["a", "b"])
            self.assertEqual(tuple(p), ("a", "b"))
            self.assertEqual(set(p), {"a", "b"})
            self.assertEqual(frozenset(p), {"a", "b"})
            c = dict(p)
            c["z"] = 1
            self.assertEqual(d, {"a": 1, "b": 2})
        self.assertIn("m", list(vars(Bound)))

    def test_declined_leaf_bodies(self):
        class Hooked:
            def __getattr__(self, name):
                if name == "bad":
                    raise AttributeError(name)
                if name == "worse":
                    raise KeyError(name)
                return sys._getframe(1).f_code.co_name, name

        def probe(x, name):
            return getattr(x, name)

        def caught(x, name):
            try:
                return getattr(x, name)
            except AttributeError as e:
                return e.args

        x = Hooked()
        for _ in range(ROUNDS):
            self.assertEqual(probe(x, "n"), ("probe", "n"))
            self.assertEqual(caught(x, "n"), ("caught", "n"))
            self.assertEqual(caught(x, "bad"), ("bad",))
            self.assertIsNone(getattr(x, "bad", None))
        for _ in range(100):
            names = []
            tb = None
            try:
                caught(x, "worse")
            except KeyError as e:
                tb = e.__traceback__
            while tb:
                names.append(tb.tb_frame.f_code.co_name)
                tb = tb.tb_next
            self.assertEqual(names[1:], ["caught", "__getattr__"])


if __name__ == "__main__":
    unittest.main()
