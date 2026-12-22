"""Adapters over iterators written in Python, and callbacks with effects.

`zip`, `enumerate`, `islice` and `chain` step an instance's `__next__`
without leaving compiled code, `map`, `filter`, `reduce`, `starmap` and
`accumulate` call methods and callable instances that store: what each step
consumes, the order of the effects, and what an error leaves behind must be
the same as through the general calls.
"""

import functools
import itertools
import sys
import unittest


class Count:
    def __init__(self, stop):
        self.n = 0
        self.stop = stop

    def __iter__(self):
        return self

    def __next__(self):
        if self.n >= self.stop:
            raise StopIteration
        self.n += 1
        return self.n


class CountEnds(Count):
    """Its last step stores too."""

    def __next__(self):
        self.n += 1
        if self.n > self.stop:
            raise StopIteration
        return self.n


class CountCalls(Count):
    """Its step calls, so it never evaluates in place."""

    def __next__(self):
        if self.n >= self.stop:
            raise StopIteration
        self.n = self.after(self.n)
        return self.n

    def after(self, n):
        return n + 1


class CountSlots:
    __slots__ = ("n", "stop")

    __init__ = Count.__init__
    __iter__ = Count.__iter__
    __next__ = Count.__next__


class CountRaises(Count):
    def __next__(self):
        self.n += 1
        if self.n == self.stop:
            raise ValueError(self.n)
        return self.n


SOURCES = Count, CountEnds, CountCalls, CountSlots


class Cell:
    def __init__(self):
        self.last = None
        self.count = 0

    def set(self, x):
        self.last = x
        return x

    def over(self, x):
        self.last = x
        return x > 5

    def pair(self, a, b):
        self.last = a
        return b

    def add(self, a, b):
        self.count += 1
        return a + b

    def three(self, a, b, c):
        self.last = b
        return a + c


class Call(Cell):
    def __call__(self, x):
        self.last = x
        return x


class CallPure(Cell):
    def __call__(self, x):
        return x


class CallTwo(Cell):
    def __call__(self, a, b):
        self.last = a
        return b


REPEAT = 300


class PythonSourceTest(unittest.TestCase):
    def test_for(self):
        for cls in SOURCES:
            for _ in range(REPEAT):
                it = cls(5)
                out = []
                for x in it:
                    out.append(x)
                self.assertEqual(out, [1, 2, 3, 4, 5])

    def test_enumerate(self):
        for cls in SOURCES:
            for _ in range(REPEAT):
                out = []
                for i, x in enumerate(cls(4), 7):
                    out.append((i, x))
                self.assertEqual(out, [(7, 1), (8, 2), (9, 3), (10, 4)])
                self.assertEqual(list(enumerate(cls(3))), [(0, 1), (1, 2), (2, 3)])
                pairs = []
                for p in enumerate(cls(3)):
                    pairs.append(p)
                self.assertEqual(pairs, [(0, 1), (1, 2), (2, 3)])

    def test_enumerate_big(self):
        for cls in SOURCES:
            e = enumerate(cls(4), sys.maxsize - 1)
            self.assertEqual(
                [i - sys.maxsize for i, _ in e],
                [-1, 0, 1, 2],
            )

    def zips(self, step):
        for cls in SOURCES:
            extra = cls is CountEnds
            for _ in range(REPEAT):
                a, b = cls(5), cls(3)
                self.assertEqual(step(zip(a, b)), [(1, 1), (2, 2), (3, 3)])
                # The first source gave an item more than the pairs made.
                self.assertEqual((a.n, b.n), (4, 3 + extra))
                a, b = cls(3), cls(5)
                self.assertEqual(step(zip(a, b)), [(1, 1), (2, 2), (3, 3)])
                self.assertEqual((a.n, b.n), (3 + extra, 3))
                a, xs = cls(9), iter([7, 8])
                self.assertEqual(step(zip(a, xs)), [(1, 7), (2, 8)])
                self.assertEqual(a.n, 3)
                a, xs = cls(2), iter([7, 8, 9, 10])
                self.assertEqual(step(zip(xs, a)), [(7, 1), (8, 2)])
                self.assertEqual(next(xs), 10)

    def test_zip_pairs(self):
        def step(z):
            out = []
            for x, y in z:
                out.append((x, y))
            return out

        self.zips(step)

    def test_zip_tuples(self):
        def step(z):
            out = []
            for p in z:
                out.append(p)
            return out

        self.zips(step)

    def test_zip_drained(self):
        self.zips(list)
        self.zips(lambda z: list(dict(z).items()))

    def test_zip_dict_sources(self):
        d = dict.fromkeys("abcdef")
        for cls in SOURCES:
            for _ in range(REPEAT):
                out = []
                for k, x in zip(d, cls(4)):
                    out.append(k + str(x))
                self.assertEqual(out, ["a1", "b2", "c3", "d4"])

    def test_zip_same_source(self):
        for cls in SOURCES:
            for _ in range(REPEAT):
                it = cls(7)
                out = []
                for x, y in zip(it, it):
                    out.append((x, y))
                self.assertEqual(out, [(1, 2), (3, 4), (5, 6)])

    def test_zip_strict(self):
        for cls in SOURCES:
            for _ in range(REPEAT // 10):
                out = []
                with self.assertRaisesRegex(ValueError, "argument 2 is shorter"):
                    for x, y in zip(cls(4), cls(3), strict=True):
                        out.append((x, y))
                self.assertEqual(out, [(1, 1), (2, 2), (3, 3)])

    def test_raises(self):
        for _ in range(REPEAT):
            it = CountRaises(3)
            e = enumerate(it)
            out = []
            with self.assertRaises(ValueError) as cm:
                for i, x in e:
                    out.append((i, x))
            self.assertEqual(cm.exception.args, (3,))
            self.assertEqual(out, [(0, 1), (1, 2)])
            # The index counts the items made.
            self.assertEqual(next(e), (2, 4))
            it = CountRaises(3)
            xs = iter("abcdef")
            z = zip(xs, it)
            out = []
            with self.assertRaises(ValueError):
                for k, x in z:
                    out.append((k, x))
            self.assertEqual(out, [("a", 1), ("b", 2)])
            self.assertEqual(next(z), ("d", 4))

    def test_islice(self):
        for cls in SOURCES:
            for _ in range(REPEAT):
                it = cls(20)
                self.assertEqual(list(itertools.islice(it, 3)), [1, 2, 3])
                self.assertEqual(it.n, 3)
                out = []
                for x in itertools.islice(it, 2, 9, 3):
                    out.append(x)
                self.assertEqual(out, [6, 9, 12])
                self.assertEqual(it.n, 12)
                self.assertEqual(list(itertools.islice(it, 3, 3)), [])
                self.assertEqual(it.n, 15)
                self.assertEqual(list(itertools.islice(it, 1, None, 2)), [17, 19])

    def test_chain(self):
        for cls in SOURCES:
            for _ in range(REPEAT):
                out = []
                for x in itertools.chain(cls(2), [8, 9], cls(1), cls(0), cls(2)):
                    out.append(x)
                self.assertEqual(out, [1, 2, 8, 9, 1, 1, 2])

    def test_class_changes(self):
        class It(Count):
            pass

        def doubled(self):
            self.n += 1
            return self.n * 2

        for wrap in (iter, enumerate, lambda it: zip("a" * 90, it),
                     lambda it: itertools.islice(it, 90)):
            out = []
            for x in wrap(It(200)):
                x = x[1] if isinstance(x, tuple) else x
                out.append(x)
                if x == 40:
                    It.__next__ = doubled
                if len(out) == 45:
                    break
            del It.__next__
            self.assertEqual(out[:40], list(range(1, 41)))
            self.assertEqual(out[40:], [82, 84, 86, 88, 90])

    def test_owned_items(self):
        class Boxes(Count):
            def __next__(self):
                if self.n >= self.stop:
                    raise StopIteration
                self.n += 1
                return [self.n]

        for _ in range(REPEAT):
            got = [x for _, x in enumerate(Boxes(6))]
            got += [x for _, x in zip("abcdef", Boxes(6))]
            got += [x for x in itertools.islice(Boxes(9), 6)]
            self.assertEqual(got, [[i] for i in range(1, 7)] * 3)
            self.assertEqual(len({sys.getrefcount(x) for x in got}), 1)


class EffectCallbackTest(unittest.TestCase):
    def test_map(self):
        xs = list(range(9))
        for _ in range(REPEAT):
            for f in (c := Cell()).set, (c := Call()):
                owner = getattr(f, "__self__", f)
                self.assertEqual(list(map(f, xs)), xs)
                self.assertEqual(owner.last, 8)
                out = []
                for x in map(f, xs):
                    self.assertEqual(owner.last, x)
                    out.append(x)
                self.assertEqual(out, xs)
            self.assertEqual(list(map(CallPure(), xs)), xs)
            out = []
            for x in map(CallPure(), xs):
                out.append(x)
            self.assertEqual(out, xs)

    def test_filter(self):
        xs = list(range(9))
        for _ in range(REPEAT):
            c = Cell()
            self.assertEqual(list(filter(c.over, xs)), [6, 7, 8])
            out = []
            for x in filter(c.over, xs):
                self.assertEqual(c.last, x)
                out.append(x)
            self.assertEqual(out, [6, 7, 8])
            self.assertEqual(c.last, 8)

    def test_several_arguments(self):
        xs, ys, zs = [1, 2, 3], [4, 5, 6, 7], [7, 8, 9]
        for _ in range(REPEAT):
            c = Cell()
            self.assertEqual(list(map(c.pair, xs, ys)), [4, 5, 6])
            self.assertEqual(c.last, 3)
            self.assertEqual(list(map(CallTwo(), xs, ys)), [4, 5, 6])
            self.assertEqual(list(map(c.three, xs, ys, zs)), [8, 10, 12])
            self.assertEqual(c.last, 6)
            out = []
            for x in map(c.pair, ys, xs):
                out.append(x)
            self.assertEqual(out, xs)
            self.assertEqual(functools.reduce(c.add, ys), 22)
            self.assertEqual(functools.reduce(c.add, ys, 1), 23)
            self.assertEqual(functools.reduce(c.add, iter(ys)), 22)
            self.assertEqual(c.count, 10)
            self.assertEqual(list(itertools.accumulate(ys, c.add)), [4, 9, 15, 22])
            self.assertEqual(
                list(itertools.starmap(c.add, zip(xs, ys))), [5, 7, 9]
            )
            self.assertEqual(list(itertools.starmap(c.add, [[1, 2], (3, 4)])), [3, 7])

    def test_defaults_and_mismatch(self):
        def f(a, b, c=[10]):
            c[0] += 1
            return a + b

        xs = [1, 2, 3]
        for _ in range(REPEAT):
            self.assertEqual(list(map(f, xs, xs)), [2, 4, 6])
            self.assertEqual(functools.reduce(f, xs), 6)
        self.assertEqual(f.__defaults__[0][0], 10 + 5 * REPEAT)
        for bad in Cell().set, Call(), lambda a: a:
            with self.assertRaises(TypeError):
                list(map(bad, xs, xs))
            with self.assertRaises(TypeError):
                functools.reduce(bad, xs)

    def test_errors(self):
        class Picky(Cell):
            def __call__(self, x):
                self.last = x
                return 10 // x

            def two(self, a, b):
                self.last = a
                return a // b

        for _ in range(REPEAT):
            p = Picky()
            out = []
            m = map(p, [5, 2, 0, 1])
            names = []
            tb = None
            # (`assertRaises` would clear the traceback.)
            try:
                for x in m:
                    out.append(x)
            except ZeroDivisionError as e:
                tb = e.__traceback__
            while tb:
                names.append(tb.tb_frame.f_code.co_name)
                tb = tb.tb_next
            self.assertEqual(names, ["test_errors", "__call__"])
            self.assertEqual((out, p.last), ([2, 5], 0))
            self.assertEqual(list(m), [10])
            m = map(p.two, [4, 3, 2], [2, 0, 1])
            with self.assertRaises(ZeroDivisionError):
                list(m)
            self.assertEqual(list(m), [2])

    def test_stop_iteration(self):
        class Stops(Cell):
            def __call__(self, x):
                self.last = x
                if x == 3:
                    raise StopIteration
                return x

            def two(self, a, b):
                return self(a)

        for _ in range(REPEAT):
            s = Stops()
            out = []
            m = map(s, range(1, 6))
            for x in m:
                out.append(x)
            self.assertEqual((out, s.last), ([1, 2], 3))
            self.assertEqual(list(m), [4, 5])
            self.assertEqual(list(map(s.two, [1, 2, 3, 4], [0] * 4)), [1, 2])

    def test_reentered(self):
        # The callback steps the iterator it is being called for.
        class Skips:
            def __call__(self, x):
                self.last = next(self.xs, None)
                return x

            def two(self, a, b):
                next(self.xs, None)
                return a, b

        for _ in range(REPEAT):
            s = Skips()
            s.xs = iter(list(range(8)))
            out = []
            for x in map(s, s.xs):
                out.append((x, s.last))
            self.assertEqual(out, [(0, 1), (2, 3), (4, 5), (6, 7)])
            s.xs = iter([1, 2, 3, 4, 5])
            self.assertEqual(
                list(map(s.two, s.xs, "abc")), [(1, "a"), (3, "b"), (5, "c")]
            )

    def test_call_changes(self):
        class F(Cell):
            def __call__(self, x):
                self.last = x
                return x

        def negated(self, x):
            self.last = -x
            return -x

        old = F.__call__
        f, out = F(), []
        for x in map(f, range(100)):
            out.append(x)
            if x == 60:
                F.__call__ = negated
        self.assertEqual(out, list(range(61)) + [-x for x in range(61, 100)])
        F.__call__ = old
        self.assertEqual(list(map(f, [1, 2])), [1, 2])

    def test_instance_call_attribute(self):
        # A `__call__` on the instance itself is not what a call finds.
        c = Call()
        c.__call__ = lambda x: "no"
        self.assertEqual(list(map(c, range(300))), list(range(300)))


class StoreReadBackTest(unittest.TestCase):
    def test_getattribute(self):
        class A:
            def __getattribute__(self, k):
                if k == "n":
                    return -1
                return object.__getattribute__(self, k)

            def put(self, v):
                self.n = v
                return self.n

            __call__ = put

            def __iter__(self):
                return self

            def __next__(self):
                self.n = 5
                return self.n

        a = A()
        for i in range(3000):
            self.assertEqual(a.put(i), -1)
        self.assertEqual(set(map(a, range(3000))), {-1})
        self.assertEqual({x for _, x in zip(range(3000), a)}, {-1})
        self.assertEqual({next(a) for _ in range(3000)}, {-1})
        self.assertEqual(object.__getattribute__(a, "n"), 5)

    def test_read_back(self):
        class B:
            def __init__(self):
                self.n = 0
                self.m = []

            def add(self, x):
                self.n += x
                return self.n

            def twice(self, x):
                self.n += x
                self.n += self.n
                return self.n

            def cross(self, other):
                self.n += 1
                other.n = 100
                return self.n

            def shift(self, x):
                self.n = self.n + 1
                x = self.n
                self.n = 0
                return x, self.n

            def branch(self, x):
                self.n += 1
                if x:
                    self.n = 7
                return self.n

            def append(self, x):
                self.m = self.m + [x]
                return self.m

        class C(B):
            __slots__ = ("k",)

        class P(B):
            @property
            def n(self):
                return self._n * 10

            @n.setter
            def n(self, v):
                self._n = v

        for cls in B, C:
            b, o = cls(), cls()
            for i in range(1, 2000):
                self.assertEqual(b.add(1), 1)
                self.assertEqual(b.twice(2), 6)
                self.assertEqual(b.cross(o), 7)
                self.assertEqual(b.cross(b), 100)
                self.assertEqual(b.shift(None), (101, 0))
                self.assertEqual(b.branch(0), 1)
                self.assertEqual(b.branch(1), 7)
                b.n = 0
                m = b.append(i)
                self.assertIs(m, b.m)
                self.assertEqual(m, [i])
                b.m = []
        p = P()
        for _ in range(2000):
            self.assertEqual(p.add(3), 30)
            p.n = 0


if __name__ == "__main__":
    unittest.main()
