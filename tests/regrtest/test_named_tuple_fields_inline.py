"""Fields of named tuples read in loops and in small methods."""

import collections
import sys
import threading
import typing
import unittest

N = 3000

Point = collections.namedtuple("Point", "x y")


class Rec(typing.NamedTuple):
    a: int
    b: str
    c: list = None

    def total(self):
        return self.a + len(self.b)

    @property
    def twice(self):
        return self.a * 2


class Sub(Point):
    __slots__ = ()

    def norm(self):
        return self.x * self.x + self.y * self.y


class WithDict(Point):
    pass


class Reads(unittest.TestCase):
    def test_locals_and_items(self):
        def run(ps):
            total = 0
            for p in ps:
                total += p.x + p.y * p.x
            for i in range(len(ps)):
                total += ps[i].x - ps[i].y
            return total

        ps = [Point(i, i + 1) for i in range(N)]
        want = sum(i + (i + 1) * i - 1 for i in range(N))
        self.assertEqual(run(ps), want)
        self.assertEqual(run([Point(float(i), 0) for i in range(N)]), sum(range(N)) * 2.0)

    def test_methods(self):
        def run(r, s, n):
            total = 0
            for i in range(n):
                total += r.total() + r.twice + s.norm()
            return total

        self.assertEqual(run(Rec(1, "ab"), Sub(3, 4), N), (3 + 2 + 25) * N)

    def test_values_keep_their_references(self):
        item = [1]
        r = Rec(1, "s", item)

        def run(n):
            kept = None
            for i in range(n):
                kept = r.c
                r.c.append(i)
                Rec(i, "t", item).c
            return kept

        before = sys.getrefcount(item)
        got = run(N)
        self.assertIs(got, item)
        self.assertEqual(len(item), N + 1)
        del got
        self.assertEqual(sys.getrefcount(item), before)

    def test_the_last_reference_goes(self):
        gone = []

        class V:
            def __init__(self, i):
                self.i = i

            def __del__(self):
                gone.append(self.i)

        def make(i):
            return Point(V(i), i)

        def run(n):
            total = 0
            for i in range(n):
                v = make(i).x
                total += v.i
            return total

        self.assertEqual(run(N), sum(range(N)))
        self.assertEqual(gone, list(range(N)))

    def test_other_classes_at_the_site(self):
        class Plain:
            def __init__(self, x):
                self.x = x

        class Prop:
            x = property(lambda self: 7)

        Other = collections.namedtuple("Other", "y x")

        def run(xs):
            return [v.x for v in xs]

        def loop(xs):
            out = []
            for v in xs:
                out.append(v.x)
            return out

        for f in (run, loop):
            self.assertEqual(f([Point(1, 2)] * N), [1] * N)
            mixed = [Point(1, 2), Plain(3), Prop(), Other(4, 5), Sub(6, 0)] * (N // 5)
            self.assertEqual(f(mixed), [1, 3, 7, 5, 6] * (N // 5))
            with self.assertRaises(AttributeError):
                f([Point(1, 2), (1, 2)])

    def test_instances_dont_shadow(self):
        w = WithDict(1, 2)
        w.__dict__["x"] = 9
        w.z = 5

        def run(n):
            total = 0
            for i in range(n):
                total += w.x + w.z
            return total

        self.assertEqual(run(N), 6 * N)

    def test_the_class_changes(self):
        class P(Point):
            __slots__ = ()

        def run(n):
            out = []
            p = P(1, 2)
            for i in range(n):
                if i == n // 2:
                    P.x = property(lambda self: -1)
                out.append(p.x)
            return out

        half = N // 2
        self.assertEqual(run(N), [1] * half + [-1] * (N - half))

    def test_the_local_changes_class_in_the_loop(self):
        class A(Point):
            pass

        class B(Point):
            x = 10

        def run(n):
            p = A(1, 2)
            total = 0
            for i in range(n):
                total += p.x
                p.__class__ = B if i % 2 else A
                total += p.x
            return total

        want = 0
        x = 1
        for i in range(N):
            want += x
            x = 10 if i % 2 else 1
            want += x
        self.assertEqual(run(N), want)

    def test_short_tuples(self):
        def run(ps):
            total = 0
            for p in ps:
                total += p.y
            return total

        short = tuple.__new__(Point, (1,))
        self.assertEqual(run([Point(1, 2)] * N), 2 * N)
        with self.assertRaises(IndexError):
            run([Point(1, 2)] * N + [short])

    def test_threads(self):
        p = Point([0], 1)

        def run(out):
            total = 0
            for i in range(N * 3):
                total += p.y + len(p.x)
            out.append(total)

        out = []
        ts = [threading.Thread(target=run, args=(out,)) for _ in range(3)]
        for t in ts:
            t.start()
        run(out)
        for t in ts:
            t.join()
        self.assertEqual(out, [N * 6] * 4)


if __name__ == "__main__":
    unittest.main()
