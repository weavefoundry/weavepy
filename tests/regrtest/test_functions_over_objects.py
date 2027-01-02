"""Small functions called with objects from loops, whose bodies compiled
code runs where they're called, and loops that keep an item in another
variable: results, errors, stores and references have to be a call's."""

import gc
import sys
import unittest
import weakref

ROUNDS = 400


class Point:
    def __init__(self, x, y):
        self.x = x
        self.y = y
        self.n = 0


class Tall(Point):
    pass


class Slotted:
    __slots__ = ("x", "y", "n")

    def __init__(self, x, y):
        self.x = x
        self.y = y
        self.n = 0


class Swapped:
    """The same fields in another order."""

    def __init__(self, x, y):
        self.n = 0
        self.y = y
        self.x = x


class Computed:
    def __init__(self, x, y):
        self._x = x
        self.y = y
        self.n = 0
        self.reads = 0

    @property
    def x(self):
        self.reads += 1
        return self._x


def scaled(p, k):
    return p.x * k


def dot(a, b):
    return a.x * b.x + a.y * b.y


def closer(a, b, limit=5):
    return a.x < b.x and b.x - a.x < limit


def side(p):
    if p.x > p.y:
        return 1
    if p.x < p.y:
        return -1
    return 0


def move(p, dx, dy):
    p.x += dx
    p.y += dy


def count(p):
    p.n += 1
    return p.n


def ratio(p):
    return p.x // p.y


def points(n, cls=Point):
    return [cls(i, n - i) for i in range(n)]


def total(xs, k):
    out = 0
    for p in xs:
        out += scaled(p, k)
    return out


def dots(xs, ys):
    out = 0
    for a in xs:
        for b in ys:
            out += dot(a, b)
    return out


def near(xs):
    out = 0
    for a in xs:
        for b in xs:
            if closer(a, b):
                out += 1
            if closer(a, b, limit=2):
                out += 100
    return out


def sides(xs):
    out = 0
    for p in xs:
        out = out * 3 + side(p) + 1
    return out


def shift(xs, dx):
    for p in xs:
        move(p, dx, 1)


def counted(xs):
    out = 0
    for p in xs:
        out += count(p)
    return out


CLASSES = (Point, Tall, Slotted, Swapped, Computed)


class Calls(unittest.TestCase):
    def test_reads(self):
        for cls in CLASSES:
            xs = points(8, cls)
            want = sum(i * 3 for i in range(8))
            for _ in range(ROUNDS):
                self.assertEqual(total(xs, 3), want)
            self.assertEqual(total(xs, 0.5), want / 6)
            self.assertEqual(total(points(8, Computed), 3), want)

    def test_two_objects(self):
        xs, ys = points(5), points(4, Slotted)
        want = sum(a * b + (5 - a) * (4 - b) for a in range(5) for b in range(4))
        for _ in range(ROUNDS):
            self.assertEqual(dots(xs, ys), want)
        self.assertEqual(dots(ys, xs), want)
        ys[2] = Swapped(2, 2)
        self.assertEqual(dots(xs, ys), want)
        ys[2] = Point(2.5, 2)
        self.assertEqual(dots(xs, ys), want + 0.5 * 10)

    def test_defaults_and_short_circuits(self):
        xs = points(9)
        want = sum(
            (a < b and b - a < 5) + 100 * (a < b and b - a < 2)
            for a in range(9)
            for b in range(9)
        )
        for _ in range(ROUNDS):
            self.assertEqual(near(xs), want)

    def test_branches(self):
        for cls in CLASSES:
            xs = points(7, cls)
            want = 0
            for i in range(7):
                want = want * 3 + (i > 7 - i) - (i < 7 - i) + 1
            for _ in range(ROUNDS):
                self.assertEqual(sides(xs), want)

    def test_stores(self):
        for cls in (Point, Slotted, Swapped):
            xs = points(6, cls)
            for _ in range(ROUNDS):
                shift(xs, 2)
            self.assertEqual([p.x for p in xs], [i + 2 * ROUNDS for i in range(6)])
            self.assertEqual([p.y for p in xs], [6 - i + ROUNDS for i in range(6)])
            shift(xs, 0.5)
            self.assertEqual(xs[0].x, 2 * ROUNDS + 0.5)
            for k in range(ROUNDS):
                self.assertEqual(counted(xs), 6 * (k + 1))
        frozen = points(3, Computed)
        with self.assertRaises(AttributeError):
            shift(frozen, 1)
        self.assertEqual([p.y for p in frozen], [3, 2, 1])

    def test_errors(self):
        def run(xs):
            out = 0
            for p in xs:
                out += ratio(p)
            return out

        xs = points(6)
        for _ in range(ROUNDS):
            self.assertEqual(run(xs), sum(i // (6 - i) for i in range(6)))
        xs[3].y = 0
        try:
            run(xs)
        except ZeroDivisionError as e:
            tb = e.__traceback__
            names = []
            while tb is not None:
                names.append((tb.tb_frame.f_code.co_name, tb.tb_lineno))
                tb = tb.tb_next
            self.assertEqual([n for n, _ in names[1:]], ["run", "ratio"])
            self.assertEqual(
                names[-1][1], ratio.__code__.co_firstlineno + 1)
        else:
            self.fail("no error")
        xs[3] = None
        with self.assertRaisesRegex(AttributeError, "'x'"):
            run(xs)
        del xs[3:]
        del xs[1].y
        with self.assertRaisesRegex(AttributeError, "'y'"):
            run(xs)

    def test_big_results(self):
        xs = points(4)
        for _ in range(ROUNDS):
            total(xs, 7)
        self.assertEqual(total(xs, 1 << 62), 6 << 62)
        xs[2].x = 1 << 80
        self.assertEqual(total(xs, 3), 3 * (4 + (1 << 80)))

    def test_no_result(self):
        def run(xs):
            seen = 0
            for p in xs:
                if move(p, 1, 0) is None:
                    seen += 1
                r = move(p, 1, 0)
            return seen, r

        xs = points(5)
        for _ in range(ROUNDS):
            self.assertEqual(run(xs), (5, None))
        self.assertEqual(xs[4].x, 4 + 2 * 5 * ROUNDS // 5)

    def test_the_function_and_the_class_change(self):
        global scaled
        xs = points(5)
        for _ in range(ROUNDS):
            self.assertEqual(total(xs, 2), 20)
        old = scaled
        try:
            scaled = lambda p, k: -p.x
            self.assertEqual(total(xs, 2), -10)
            scaled = old
            code = old.__code__
            old.__code__ = (lambda p, k: p.y).__code__
            self.assertEqual(total(xs, 2), 15)
            old.__code__ = code
            self.assertEqual(total(xs, 2), 20)
            Point.x = property(lambda self: 100, lambda self, v: None)
            self.assertEqual(total(xs, 2), 1000)
            del Point.x
            self.assertEqual(total(xs, 2), 20)
        finally:
            scaled = old

    def test_objects_that_go(self):
        def run(n):
            out = 0
            for i in range(n):
                p = Point(i, 1)
                out += scaled(p, 2) + dot(p, p)
            return out

        want = sum(2 * i + i * i + 1 for i in range(50))
        for _ in range(ROUNDS // 4):
            self.assertEqual(run(50), want)
        xs = points(4)
        base = [sys.getrefcount(p) for p in xs]
        for _ in range(ROUNDS):
            total(xs, 2)
            dots(xs, xs)
        self.assertEqual([sys.getrefcount(p) for p in xs], base)
        refs = [weakref.ref(p) for p in xs]
        del xs
        gc.collect()
        self.assertEqual([r() for r in refs], [None] * 4)


class Kept(unittest.TestCase):
    """A loop's item kept in other variables."""

    def test_the_last_ones(self):
        def run(xs):
            last = older = None
            out = 0
            for t in xs:
                if older is not None:
                    out += older.x * 100 + last.x * 10 + t.x
                older = last
                last = t
            return out, older, last

        for cls in (Point, Slotted):
            xs = points(9, cls)
            want = sum((i - 2) * 100 + (i - 1) * 10 + i for i in range(2, 9))
            for _ in range(ROUNDS):
                out, a, b = run(xs)
                self.assertEqual(out, want)
                self.assertIs(a, xs[-2])
                self.assertIs(b, xs[-1])
        self.assertEqual(run([]), (0, None, None))
        mixed = [Point(1, 0), Slotted(2, 0), Point(3, 0), Swapped(4, 0)]
        self.assertEqual(run(mixed)[0], 123 + 234)

    def test_the_largest_two(self):
        def run(xs):
            first = second = xs[0]
            for t in xs:
                if t.x > first.x:
                    second = first
                    first = t
                elif t.x > second.x:
                    second = t
            return first, second

        for order in ([5, 1, 9, 7, 3, 8], [0, 1, 2, 3, 4, 5], [5, 4, 3, 2, 1, 0]):
            xs = [Point(i, 0) for i in order]
            for _ in range(ROUNDS):
                a, b = run(xs)
            self.assertEqual(a.x, max(order))
            if order[0] != max(order):
                self.assertEqual(b.x, sorted(order)[-2])

    def test_rotated(self):
        def run(xs):
            a = b = c = xs[0]
            out = 0
            for t in xs:
                a, b, c = b, c, t
                out = out * 7 + a.x * 4 + b.x * 2 + c.x
                b, c = c, b
                out += b.x - c.x
            return out % 1000003, a, b, c

        def plain(order):
            a = b = c = order[0]
            out = 0
            for t in order:
                a, b, c = b, c, t
                out = out * 7 + a * 4 + b * 2 + c
                b, c = c, b
                out += b - c
            return out % 1000003, a, b, c

        order = [3, 1, 4, 1, 5, 9, 2, 6]
        xs = [Point(i, 0) for i in order]
        want = plain(order)
        for _ in range(ROUNDS):
            out, a, b, c = run(xs)
            self.assertEqual((out, a.x, b.x, c.x), want)

    def test_kept_across_loops(self):
        def run(rows):
            best = None
            for row in rows:
                for t in row:
                    if best is None or t.x > best.x:
                        best = t
                best.n += 1
            return best

        rows = [points(4), points(9), points(6)]
        for _ in range(ROUNDS):
            self.assertIs(run(rows), rows[1][8])
        self.assertEqual(rows[1][8].n, 2 * ROUNDS)
        self.assertEqual(rows[0][3].n, ROUNDS)

    def test_items_that_go_while_kept(self):
        def run(xs):
            last = None
            out = 0
            for t in xs:
                if last is not None:
                    out += last.x
                    xs[last.y] = None
                last = t
            return out, last.x

        for _ in range(ROUNDS):
            xs = [Point(i, i) for i in range(8)]
            refs = [weakref.ref(t) for t in xs]
            self.assertEqual(run(xs), (21, 7))
            self.assertEqual([t is None for t in xs], [True] * 7 + [False])
            del xs
            self.assertEqual([r() for r in refs], [None] * 8)


if __name__ == "__main__":
    unittest.main()
