"""Interpreted calls, returns, unpacking, and attribute reads: the short
paths must give what the full ones give, whatever runs in between."""

import collections
import functools
import gc
import sys
import unittest
import warnings

ROUNDS = 700


class Plain:
    def __init__(self, value):
        self.value = value

    def get(self):
        value = self.value
        self.last = value
        return value

    def twice(self, other=2):
        total = self.get()
        self.count = other
        return total * other


def add(a, b=10, c=100):
    parts = [a, b]
    parts.append(c)
    return sum(parts)


def outer(n):
    done = []
    for i in range(n):
        done.append(add(i))
    return done


class SimpleCalls(unittest.TestCase):
    def test_calls_then_constructors(self):
        # A finished call's record is used again by a constructor, whose
        # return hands over the instance and not what __init__ returned.
        class Pair:
            def __init__(self, left, right):
                self.left = Plain(left)
                self.right = Plain(right)
                self.sum = add(left, right, 0)

        def build(n):
            made = []
            for i in range(n):
                p = Pair(i, i + 1)
                made.append((p.sum, p.left.get(), p.right.twice()))
            return made

        for _ in range(12):
            got = build(150)
            self.assertEqual(got, [(2 * i + 1, i, 2 * i + 2)
                                   for i in range(150)])

    def test_operators_after_calls(self):
        class Num:
            def __init__(self, n):
                self.n = n

            def step(self):
                n = self.n
                self.seen = n
                return n

            def __add__(self, other):
                return Num(self.step() + other.step())

            def __eq__(self, other):
                return self.step() == other.step()

            def __hash__(self):
                return hash(self.step())

            def __contains__(self, item):
                return item == self.step()

            def __len__(self):
                return self.step()

            def __bool__(self):
                return self.step() > 3

        for i in range(ROUNDS):
            a, b = Num(i), Num(3)
            self.assertEqual((a + b).n, i + 3)
            self.assertIs(a == b, i == 3)
            self.assertIs(a != b, i != 3)
            self.assertIs(i in a, True)
            self.assertIs((i + 1) in a, False)
            self.assertEqual(len(a), i)
            self.assertIs(bool(a), i > 3)

    def test_defaults(self):
        def f(a, b=1, c=2):
            seen = [a, b, c]
            return seen

        for _ in range(ROUNDS):
            self.assertEqual(f(0), [0, 1, 2])
            self.assertEqual(f(0, 5), [0, 5, 2])
            self.assertEqual(f(0, 5, 6), [0, 5, 6])
        f.__defaults__ = (7, 8)
        for _ in range(5):
            self.assertEqual(f(0), [0, 7, 8])
        f.__defaults__ = None
        with self.assertRaises(TypeError):
            f(0)
        self.assertEqual(f(0, 1, 2), [0, 1, 2])

    def test_code_replaced(self):
        def f(a):
            out = [a]
            return out

        def other(a):
            out = (a, a)
            return out

        def makes(a):
            yield a
            yield a + 1

        def call(x):
            return f(x)

        for i in range(ROUNDS):
            self.assertEqual(call(i), [i])
        f.__code__ = other.__code__
        for i in range(5):
            self.assertEqual(call(i), (i, i))
        with warnings.catch_warnings():
            warnings.simplefilter("ignore", DeprecationWarning)
            f.__code__ = makes.__code__
        for i in range(5):
            self.assertEqual(list(call(i)), [i, i + 1])

    def test_wrong_argument_counts(self):
        def call(n):
            if n == 0:
                return add()
            if n == 4:
                return add(1, 2, 3, 4)
            return add(n)

        for _ in range(60):
            self.assertEqual(call(1), 111)
            with self.assertRaises(TypeError):
                call(0)
            with self.assertRaises(TypeError):
                call(4)

    def test_recursion(self):
        def down(n):
            kept = [n]
            return down(n - 1) + kept[0] if n else 0

        def forever(n):
            kept = [n]
            return forever(n + 1) + kept[0]

        for _ in range(20):
            self.assertEqual(down(50), 1275)
        for _ in range(3):
            with self.assertRaises(RecursionError):
                forever(0)
            self.assertEqual(down(50), 1275)

    def test_finalizers_at_return(self):
        log = []

        class Loud:
            def __init__(self, tag):
                self.tag = tag

            def __del__(self):
                log.append(self.tag)

        def use(tag):
            held = Loud(tag)
            size = len(held.tag)
            return size

        def run(n):
            for i in range(n):
                size = use(str(i))
                log.append(size)

        run(300)
        expected = []
        for i in range(300):
            expected += [str(i), len(str(i))]
        gc.collect()
        self.assertEqual(log, expected)

    def test_exceptions_leave_the_callers_state(self):
        def fail(n):
            box = [n]
            if n % 3 == 0:
                raise ValueError(box[0])
            return box[0]

        def run(n):
            out = []
            for i in range(n):
                try:
                    out.append(fail(i))
                except ValueError as e:
                    out.append(-e.args[0])
                    out.append(add(1))
            return out

        expected = []
        for i in range(400):
            expected += [i] if i % 3 else [-i, 111]
        self.assertEqual(run(400), expected)

    def test_exc_info_in_a_callee(self):
        def current():
            found = sys.exc_info()[1]
            return found

        for i in range(200):
            self.assertIsNone(current())
            try:
                raise KeyError(i)
            except KeyError as e:
                self.assertIs(current(), e)
            self.assertIsNone(current())

    def test_frames(self):
        def name():
            f = sys._getframe(1)
            return f.f_code.co_name, f.f_locals["mark"]

        def caller(mark):
            got = name()
            return got

        for i in range(300):
            self.assertEqual(caller(i), ("caller", i))

    def test_tracing_starts_and_stops(self):
        events = []

        def tracer(frame, event, arg):
            if frame.f_code.co_name in ("add", "outer"):
                events.append((frame.f_code.co_name, event))
                return tracer
            return None

        self.assertEqual(outer(300), [i + 110 for i in range(300)])
        old = sys.gettrace()
        sys.settrace(tracer)
        try:
            got = outer(2)
        finally:
            sys.settrace(old)
        self.assertEqual(got, [110, 111])
        self.assertEqual(events.count(("add", "call")), 2)
        self.assertEqual(events.count(("add", "return")), 2)
        self.assertEqual(outer(300), [i + 110 for i in range(300)])

    def test_lru_cache_misses(self):
        calls = []

        @functools.lru_cache(maxsize=8)
        def slow(n):
            calls.append(n)
            return [n]

        for i in range(ROUNDS):
            first = slow(i)
            self.assertIs(slow(i), first)
            self.assertEqual(add(i), i + 110)
        self.assertEqual(calls, list(range(ROUNDS)))

    def test_closures(self):
        def counter(step):
            total = 0

            def bump(by=1):
                nonlocal total
                total += by * step
                return total

            return bump

        for step in range(40):
            bump = counter(step)
            for i in range(30):
                self.assertEqual(bump(), step * (i + 1))

    def test_generators_between_calls(self):
        def items(n):
            for i in range(n):
                yield add(i)

        for _ in range(30):
            self.assertEqual(sum(items(20)), sum(i + 110 for i in range(20)))
            self.assertEqual([Plain(x).get() for x in items(5)],
                             [110, 111, 112, 113, 114])


Point = collections.namedtuple("Point", "x y")


class Backwards(tuple):
    def __iter__(self):
        return iter(self[::-1])


class Sub(tuple):
    pass


class Listed(list):
    pass


class Unpacking(unittest.TestCase):
    def split(self, value):
        a, b = value
        return a, b

    def test_kinds(self):
        for i in range(ROUNDS):
            for value in (Point(i, 1), Sub((i, 1)), Listed([i, 1]),
                          (i, 1), [i, 1], zip((i, 1)), {i: 0, -1: 0},
                          iter([i, 1]), (x for x in (i, 1)), "ab",
                          range(i, i + 2), map(int, (i, 1))):
                expected = value
                if isinstance(value, (tuple, list, str, range, dict)):
                    expected = tuple(iter(value))
                    self.assertEqual(self.split(value), expected)
                else:
                    a, b = self.split(value)
                    a = a[0] if isinstance(a, tuple) else a
                    b = b[0] if isinstance(b, tuple) else b
                    self.assertEqual((a, b), (i, 1))
            self.assertEqual(self.split(Backwards((i, 1))), (1, i))

    def test_sets(self):
        for i in range(300):
            self.assertEqual(set(self.split({i, -1})), {i, -1})
            self.assertEqual(set(self.split(frozenset((i, -1)))), {i, -1})

    def test_wrong_lengths(self):
        for _ in range(60):
            for value in (Sub((1,)), Listed([1]), {1}, iter([1]), (1,), "a"):
                with self.assertRaisesRegex(
                        ValueError, r"not enough values to unpack "
                                    r"\(expected 2, got 1\)"):
                    self.split(value)
            for value in (Point(1, 2) + (3,), Sub((1, 2, 3)),
                          Listed([1, 2, 3]), {1, 2, 3}, "abc"):
                with self.assertRaisesRegex(
                        ValueError, r"too many values to unpack"):
                    self.split(value)
            with self.assertRaises(TypeError):
                self.split(5)

    def test_iterator_is_read_one_past_the_end(self):
        for _ in range(60):
            it = iter([1, 2, 3, 4])
            with self.assertRaises(ValueError):
                self.split(it)
            self.assertEqual(list(it), [4])

    def test_iter_defined_later(self):
        class Later(tuple):
            pass

        value = Later((1, 2))
        for _ in range(ROUNDS):
            self.assertEqual(self.split(value), (1, 2))
        Later.__iter__ = lambda self: iter("xy")
        for _ in range(3):
            self.assertEqual(self.split(value), ("x", "y"))
        del Later.__iter__
        self.assertEqual(self.split(value), (1, 2))


class Attributes(unittest.TestCase):
    def test_reads_of_a_stacked_receiver(self):
        points = [Point(i, -i) for i in range(20)]
        plain = [Plain(i) for i in range(20)]
        for _ in range(60):
            for i in range(20):
                self.assertEqual(points[i].x - points[i].y, 2 * i)
                self.assertEqual(plain[i].value, i)
        for _ in range(60):
            with self.assertRaises(AttributeError) as caught:
                points[0].z
            self.assertEqual(caught.exception.name, "z")
            self.assertIs(caught.exception.obj, points[0])

    def test_sites_that_see_many_classes(self):
        classes = []
        for n in range(60):
            classes.append(type("C%d" % n, (), {
                "tag": n,
                "name": lambda self, n=n: [n, self.tag],
            }))
        things = [c() for c in classes]

        def read(x):
            return x.tag

        def call(x):
            return x.name()

        for _ in range(40):
            for n, x in enumerate(things):
                self.assertEqual(read(x), n)
                self.assertEqual(call(x), [n, n])
        classes[7].tag = "seven"
        classes[8].name = lambda self: "eight"
        things[9].tag = "nine"
        things[10].name = lambda: "ten"
        del classes[11].tag
        for _ in range(40):
            for n, x in enumerate(things):
                if n == 11:
                    with self.assertRaises(AttributeError):
                        read(x)
                    continue
                tag = {7: "seven", 9: "nine"}.get(n, n)
                self.assertEqual(read(x), tag)
                expected = {8: "eight", 10: "ten"}.get(n, [n, tag])
                self.assertEqual(call(x), expected)

    def test_slots_and_properties_among_many_classes(self):
        def make(n):
            if n % 3 == 0:
                class C:
                    __slots__ = ("tag",)

                    def __init__(self):
                        self.tag = n
            elif n % 3 == 1:
                class C:
                    @property
                    def tag(self):
                        return n
            else:
                class C:
                    tag = n
            return C()

        things = [make(n) for n in range(48)]

        def read(x):
            return x.tag

        for _ in range(60):
            self.assertEqual([read(x) for x in things], list(range(48)))
        del things[3].tag
        with self.assertRaises(AttributeError):
            read(things[3])
        things[3].tag = "back"
        self.assertEqual(read(things[3]), "back")


class Text(str):
    def scan(self, chars):
        i = 0
        n = len(self)
        while i < n and self[i] in chars:
            i += 1
        return i


class BuiltinSubclasses(unittest.TestCase):
    def test_text_items(self):
        for text in ("aaab", "\xe9\xe9ab", "\u4e00\u4e8c\u4e09x", ""):
            t = Text(text)
            for _ in range(200):
                self.assertEqual(t.scan(text[:3]), len(text[:3]))
                for i in range(len(text)):
                    self.assertEqual(t[i], text[i])
                    self.assertEqual(t[i - len(text)], text[i])
                    self.assertIs(type(t[i]), str)
            with self.assertRaises(IndexError):
                t[len(text)]
            with self.assertRaises(IndexError):
                t[-len(text) - 1]
            with self.assertRaises(TypeError):
                t["a"]

    def test_other_items(self):
        class L(list):
            pass

        class D(dict):
            pass

        class M(dict):
            def __missing__(self, key):
                return ("missing", key)

        class B(bytes):
            pass

        l, t, d, m, b = L("abc"), Sub("abc"), D(a=1), M(a=1), B(b"abc")
        d[2] = "two"
        d[1, 2] = "pair"
        for _ in range(ROUNDS):
            self.assertEqual((l[0], l[-1], t[0], t[-1]), ("a", "c") * 2)
            self.assertEqual((b[0], b[-1]), (97, 99))
            self.assertEqual((d["a"], d[2], d[1, 2]), (1, "two", "pair"))
            self.assertEqual((m["a"], m["b"]), (1, ("missing", "b")))
        for bad in (l, t, b):
            with self.assertRaises(IndexError):
                bad[3]
            with self.assertRaises(IndexError):
                bad[-4]
        with self.assertRaises(KeyError):
            d["b"]

    def test_getitem_defined_later(self):
        class T(str):
            pass

        t = T("abc")

        def first(x):
            return x[0]

        for _ in range(ROUNDS):
            self.assertEqual(first(t), "a")
        T.__getitem__ = lambda self, i: ("mine", i)
        for _ in range(5):
            self.assertEqual(first(t), ("mine", 0))
        del T.__getitem__
        self.assertEqual(first(t), "a")

    def test_lengths(self):
        bases = {list: "abc", tuple: "abc", str: "abc", bytes: b"abc",
                 set: "abc", frozenset: "abc", dict: [(1, 1), (2, 2), (3, 3)]}

        def size(x):
            return len(x)

        for base, content in bases.items():
            cls = type("S", (base,), {})
            x = cls(content)
            for _ in range(200):
                self.assertEqual(size(x), 3)
            cls.__len__ = lambda self: 40
            for _ in range(5):
                self.assertEqual(size(x), 40)
            cls.__len__ = lambda self: -1
            with self.assertRaises(ValueError):
                size(x)
            del cls.__len__
            self.assertEqual(size(x), 3)

        class Own(list):
            def __len__(self):
                return super().__len__() * 2

        x = Own("abc")
        for _ in range(200):
            self.assertEqual(size(x), 6)
        x.append(1)
        self.assertEqual(size(x), 8)


if __name__ == "__main__":
    unittest.main()
