"""Deques extended by iterators, calls that spread many arguments, classes
with many slots, and names that an object without attributes lacks."""

import collections
import gc
import itertools
import unittest


class Gone:
    def __init__(self, i, tell):
        self.i = i
        self.tell = tell

    def __del__(self):
        self.tell(self.i)


class DequeTests(unittest.TestCase):
    def sources(self):
        xs = list(range(500))
        yield "chain", lambda: itertools.chain(xs, xs)
        yield "nested", lambda: itertools.chain(itertools.chain(xs, "ab"), xs)
        yield "filter", lambda: filter(None, itertools.chain(xs, [0, 0]))
        yield "islice", lambda: itertools.islice(iter(xs), 3, None, 7)
        yield "enumerate", lambda: enumerate(xs)
        yield "zip", lambda: zip(xs, itertools.chain(xs, xs))
        yield "range", lambda: iter(range(500))
        yield "keys", lambda: iter(dict.fromkeys(xs))
        yield "generator", lambda: (x for x in xs)
        yield "runs code", lambda: map(lambda x: str(x).join("ab"), xs)
        yield "empty", lambda: iter(())

    def test_extend(self):
        for name, make in self.sources():
            expected = list(make())
            for maxlen in None, 0, 1, 64, 100, 5000:
                with self.subTest(source=name, maxlen=maxlen):
                    d = collections.deque([1, 2, 3], maxlen)
                    d.extend(make())
                    want = [1, 2, 3] + expected
                    if maxlen is not None:
                        want = want[max(0, len(want) - maxlen):]
                    self.assertEqual(list(d), want)
                    e = collections.deque(make(), maxlen)
                    self.assertEqual(
                        list(e), expected[-maxlen:] if maxlen else
                        [] if maxlen == 0 else expected)
                    f = collections.deque([1], maxlen)
                    f.extendleft(make())
                    self.assertEqual(list(f), (expected[::-1] + [1])[:maxlen])

    def test_an_error_partway(self):
        def stop(x):
            return 1 // (300 - x)

        for wrap in iter, enumerate:
            source = iter(range(500))
            d = collections.deque()
            with self.assertRaises(ZeroDivisionError):
                d.extend(map(stop, source))
            self.assertEqual(len(d), 300)
            self.assertEqual(next(source), 301)
        d = collections.deque()
        with self.assertRaises(TypeError):
            d.extend(itertools.chain([1, 2], [3], 4))
        self.assertEqual(list(d), [1, 2, 3])

    def test_of_itself(self):
        d = collections.deque(range(10))
        d.extend(d)
        self.assertEqual(list(d), list(range(10)) * 2)
        with self.assertRaisesRegex(RuntimeError, "mutated"):
            d.extend(iter(d))
        with self.assertRaisesRegex(RuntimeError, "mutated"):
            d.extend(itertools.chain([1], d))

    def test_an_iterator_sees_the_change(self):
        d = collections.deque(range(10))
        it = iter(d)
        next(it)
        d.extend(itertools.chain([1]))
        with self.assertRaisesRegex(RuntimeError, "mutated"):
            next(it)
        it = iter(d)
        next(it)
        d.extend(itertools.chain([]))
        self.assertEqual(next(it), 1)

    def test_items_let_go_of(self):
        seen = []
        d = collections.deque(maxlen=5)

        def tell(i):
            seen.append((i, len(d), d[-1].i if d else None))

        things = [Gone(i, tell) for i in range(20)]
        d.extend(itertools.chain(things))
        self.assertEqual(seen, [])
        things.reverse()
        source = iter([things.pop() for _ in range(20)])
        d.clear()
        del things
        gc.collect()
        seen.clear()
        d.extend(Gone(i, tell) for i in range(12))
        self.assertEqual([s[0] for s in seen], list(range(7)))
        self.assertEqual([s[1] for s in seen], [5] * 7)
        self.assertEqual([s[2] for s in seen], list(range(5, 12)))
        del source


def takes(*args, **kwargs):
    return len(args), sum(args), sorted(kwargs)


def fixed(a, b, *rest, last=None):
    return a, b, len(rest), last


class Method:
    def takes(self, *args, k=0):
        return len(args), k


class SpreadTests(unittest.TestCase):
    def test_many_arguments(self):
        for n in 0, 1, 15, 16, 17, 18, 30, 31, 64, 300:
            xs = tuple(range(n))
            ys = list(xs)
            m = Method()
            for _ in range(300):
                self.assertEqual(takes(*xs), (n, sum(xs), []))
                self.assertEqual(takes(*ys, z=1), (n, sum(xs), ["z"]))
                self.assertEqual(takes(1, *xs, 2, **{"q": 1}),
                                 (n + 2, sum(xs) + 3, ["q"]))
                self.assertEqual(m.takes(*xs, k=n), (n, n))
                if n >= 2:
                    self.assertEqual(fixed(*xs, last=n), (0, 1, n - 2, n))
                else:
                    with self.assertRaises(TypeError):
                        fixed(*xs)

    def test_many_parameters(self):
        for n in 10, 17, 33, 40, 120:
            names = ["a%d" % i for i in range(n)]
            space = {}
            exec("def f(%s, end=5): return a0, a%d, end"
                 % (", ".join(names), n - 1), space)
            f = space["f"]
            xs = list(range(n))
            for _ in range(300):
                self.assertEqual(f(*xs), (0, n - 1, 5))
                self.assertEqual(f(*xs, 6), (0, n - 1, 6))
                self.assertEqual(f(*xs, end=7), (0, n - 1, 7))
            with self.assertRaises(TypeError):
                f(*xs[1:])
            with self.assertRaises(TypeError):
                f(*xs, 1, 2)
            with self.assertRaises(TypeError):
                f(*xs, a0=1)


class SlotTests(unittest.TestCase):
    def test_many_slots(self):
        for n in 1, 31, 32, 33, 63, 64, 65, 127, 128, 129, 200:
            with self.subTest(slots=n):
                names = ["s%d" % i for i in range(n)]
                cls = type("Wide", (), {"__slots__": names})
                sub = type("Sub", (cls,), {"__slots__": ("more",)})
                loose = type("Loose", (cls,), {})
                for c in cls, sub, loose:
                    self.fill_and_read(c, names)

    def fill_and_read(self, c, names):
        first, last = names[0], names[-1]
        space = {}
        exec("def last(x): return x.%s\n"
             "def put(x, v): x.%s = v\n"
             "def drop(x): del x.%s\n" % (last, last, last), space)
        xs = [c() for _ in range(5)]
        for x in xs:
            with self.assertRaises(AttributeError):
                space["last"](x)
            for i, name in enumerate(names):
                setattr(x, name, i)
        for _ in range(300):
            for x in xs:
                self.assertEqual(space["last"](x), len(names) - 1)
                self.assertEqual(getattr(x, first), 0)
        space["put"](xs[0], [1])
        self.assertEqual(space["last"](xs[0]), [1])
        self.assertEqual(space["last"](xs[1]), len(names) - 1)
        space["drop"](xs[1])
        with self.assertRaises(AttributeError):
            space["last"](xs[1])
        self.assertFalse(hasattr(xs[1], last))
        with self.assertRaises(AttributeError):
            space["drop"](xs[1])

    def test_slots_are_freed(self):
        seen = []
        cls = type("Wide", (), {"__slots__": ["s%d" % i for i in range(80)]})
        x = cls()
        for i in range(80):
            setattr(x, "s%d" % i, Gone(i, seen.append))
        del x
        gc.collect()
        self.assertEqual(sorted(seen), list(range(80)))


class MissTests(unittest.TestCase):
    def test_before_and_after_a_first_attribute(self):
        class Bare:
            pass

        class Child(Bare):
            pass

        def has(x):
            return hasattr(x, "late"), getattr(x, "late", 5)

        for c in Bare, Child:
            x, y = c(), c()
            for _ in range(500):
                self.assertEqual(has(x), (False, 5))
            y.late = 1
            for _ in range(500):
                self.assertEqual(has(x), (False, 5))
                self.assertEqual(has(y), (True, 1))
            x.late = 2
            self.assertEqual(has(x), (True, 2))
            del x.late
            self.assertEqual(has(x), (False, 5))
        z = Child()
        for _ in range(500):
            has(z)
        Bare.late = 3
        self.assertEqual(has(z), (True, 3))
        del Bare.late
        self.assertEqual(has(z), (False, 5))
        Bare.__getattr__ = lambda self, name: 4
        self.assertEqual(has(z), (True, 4))
        del Bare.__getattr__
        self.assertEqual(has(z), (False, 5))
        z.__dict__["late"] = 6
        self.assertEqual(has(z), (True, 6))
        w = Child()
        for _ in range(500):
            has(w)
        w.__dict__ = {"late": 7}
        self.assertEqual(has(w), (True, 7))


if __name__ == "__main__":
    unittest.main()
