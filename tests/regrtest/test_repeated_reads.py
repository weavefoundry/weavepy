"""Reads, stores and calls through one variable, over and over, with
something in between that changes what an earlier one found."""

import sys
import threading
import unittest

N = 3000


class Point:
    def __init__(self, x, y):
        self.x = x
        self.y = y

    def total(self):
        return self.x + self.y

    def scaled(self, by=2, plus=0):
        return self.x * by + plus

    def grow(self, name):
        setattr(self, name, 1)

    def nothing(self):
        return None

    def add(self, x):
        self.x += x
        return self


class Other:
    def __init__(self, x, y):
        self.y = y
        self.x = x

    def total(self):
        return -1


class Slotted:
    __slots__ = ("a", "b", "c")

    def __init__(self, a, b):
        self.a = a
        self.b = b

    def total(self):
        return self.a + self.b


class ChangedBetweenReads(unittest.TestCase):
    def test_rebound_local(self):
        def f(p, q, n):
            out = 0
            for i in range(n):
                out += p.x + p.y
                p = q
                out += p.x + p.y
                p, q = q, p
            return out

        self.assertEqual(f(Point(1, 2), Point(10, 20), N), N * 60 - 27)

    def test_other_class_in_local(self):
        def f(ps):
            out = []
            for p in ps:
                a = p.x
                p = Other(a, a + 1)
                out.append((a, p.x, p.y, p.total()))
            return out

        for x, y, z, t in f([Point(i, 0) for i in range(N)]):
            self.assertEqual((y, z, t), (x, x + 1, -1))

    def test_class_reassigned(self):
        def turn(p, cls):
            p.__class__ = cls

        def f(p, n):
            out = []
            for i in range(n):
                a = p.total()
                b = p.x
                if i == n - 5:
                    turn(p, Third)
                out.append((a, b, p.x, p.total()))
            return out

        class Third(Point):
            def total(self):
                return "third"

        got = f(Point(1, 2), N)
        self.assertEqual(got[0], (3, 1, 1, 3))
        self.assertEqual(got[-5], (3, 1, 1, "third"))
        self.assertEqual(got[-1], ("third", 1, 1, "third"))

    def test_dict_published(self):
        def f(p, n):
            out = 0
            for i in range(n):
                out += p.x
                if i % 500 == 7:
                    vars(p)["x"] = 100
                out += p.x
                p.x = 1
            return out

        want = 2 * N + 99 * len(range(7, N, 500))
        self.assertEqual(f(Point(1, 2), N), want)

    def test_dict_replaced(self):
        def swap(p):
            p.__dict__ = {"y": 5, "x": 7}

        def f(p, n):
            out = []
            for i in range(n):
                a = p.x
                if i == n - 2:
                    swap(p)
                out.append((a, p.x, p.y))
            return out

        got = f(Point(1, 2), N)
        self.assertEqual(got[-3:], [(1, 1, 2), (1, 7, 5), (7, 7, 5)])

    def test_attribute_deleted(self):
        def drop(p):
            del p.x

        def f(p, n):
            for i in range(n):
                a = p.x
                if i == n - 1:
                    drop(p)
                b = p.x
            return a, b

        with self.assertRaises(AttributeError):
            f(Point(1, 2), N)

    def test_values_outgrow_their_block(self):
        def f(n):
            out = 0
            for i in range(n):
                p = Point(i, 1)
                out += p.x
                p.grow("a")
                out += p.x
                p.grow("b")
                p.grow("c")
                p.d = p.x
                p.e = p.y
                p.f = p.d + p.e
                out += p.x + p.f
            return out

        self.assertEqual(f(N), sum(4 * i + 1 for i in range(N)))

    def test_method_shadowed(self):
        def f(p, n):
            out = []
            for i in range(n):
                a = p.x
                if i == n - 1:
                    p.total = lambda: "own"
                out.append(p.total())
            return a, out[-2:]

        self.assertEqual(f(Point(1, 2), N), (1, [3, "own"]))

    def test_method_replaced(self):
        class A:
            def __init__(self):
                self.x = 1

            def m(self):
                return self.x

        def f(a, n):
            out = []
            for i in range(n):
                b = a.x
                if i == n - 2:
                    A.m = lambda self: "new"
                out.append((b, a.m()))
            return out[-3:]

        self.assertEqual(f(A(), N), [(1, 1), (1, "new"), (1, "new")])

    def test_property_added(self):
        class A:
            def __init__(self):
                self.x = 1

        def f(a, n):
            out = []
            for i in range(n):
                b = a.x
                if i == n - 1:
                    A.x = property(lambda self: "got")
                out.append((b, a.x))
            return out[-2:]

        self.assertEqual(f(A(), N), [(1, 1), (1, "got")])


class ThroughCalls(unittest.TestCase):
    def test_chained_methods(self):
        def f(n):
            p = Point(0, 5)
            for i in range(n):
                p.add(1).add(2).add(-1)
                if p.total() != p.x + 5:
                    return "bad"
            return p.x

        self.assertEqual(f(N), 2 * N)

    def test_argument_is_changed(self):
        def bump(p):
            p.x += 1
            if p.x == 50:
                p.extra = 1
            return p.x

        def f(p, n):
            out = 0
            for _ in range(n):
                a = p.x
                b = bump(p)
                out += p.x - a + (b == p.x)
            return out

        self.assertEqual(f(Point(0, 0), N), 2 * N)

    def test_global_read_between(self):
        def f(p, n):
            out = 0
            for _ in range(n):
                a = p.x
                k = touch(p)
                out += p.x - a + len(STR) + k
            return out

        self.assertEqual(f(Point(0, 0), N), 7 * N)

    def test_constructor_changes_its_argument(self):
        def f(n):
            out = 0
            for i in range(n):
                p = Point(i, 1)
                for _ in range(3):
                    out += p.x
                    Grows(p)
                    out += p.x
                    Moves(p)
                    out += p.y
                    Retypes(p)
                    out += p.x + p.y
            return out

        want = 0
        for i in range(N):
            x, y = i, 1
            for _ in range(3):
                want += x + x
                x, y = y, x
                want += y + x + y
        self.assertEqual(f(N), want)

    def test_slots(self):
        def f(s, n):
            out = 0
            for i in range(n):
                out += s.a + s.b + s.total()
                s.a = i
                s.c = s.a
                out += s.c
            return out

        want = 0
        a = 1
        for i in range(N):
            want += 2 * (a + 2) + i
            a = i
        self.assertEqual(f(Slotted(1, 2), N), want)

    def test_slot_unset(self):
        def f(s, n):
            for i in range(n):
                a = s.a
                if i == n - 1:
                    del s.b
                a += s.b
            return a

        with self.assertRaises(AttributeError):
            f(Slotted(1, 2), N)

    def test_generator_yields_between(self):
        def g(p, n):
            for _ in range(n):
                a = p.x
                yield a
                yield p.x

        p = Point(1, 2)
        out = []
        for i, v in enumerate(g(p, N)):
            out.append(v)
            if i == 2000:
                p.z = p.zz = p.zzz = p.zzzz = 0
                p.x = 9
            elif i == 4000:
                p.__class__ = Changed
        self.assertEqual(out[2000:2003], [1, 9, 9])
        self.assertEqual(out[4000:4002], [9, "changed"])

    def test_other_thread(self):
        p = Point(1, 2)
        stop = threading.Event()
        start = threading.Event()

        def work():
            start.set()
            k = 0
            while not stop.is_set():
                k += 1
                setattr(p, "n%d" % (k % 40), k)
                if k % 7 == 0:
                    vars(p).pop("n3", None)

        def f(n):
            out = 0
            for _ in range(n):
                out += p.x + p.y + p.total()
            return out

        t = threading.Thread(target=work)
        t.start()
        try:
            start.wait()
            for _ in range(20):
                self.assertEqual(f(N), 6 * N)
        finally:
            stop.set()
            t.join()

    def test_recursion_limit_in_methods(self):
        class R:
            def __init__(self):
                self.d = 0

            def down(self, n):
                self.d = n
                return self.step(n + 1)

            def step(self, n):
                return self.down(n)

        r = R()
        for _ in range(60):
            try:
                r.down(0)
            except RecursionError:
                pass
            else:
                self.fail("no RecursionError")
            self.assertGreater(r.d, sys.getrecursionlimit() // 4)
            self.assertLess(r.d, sys.getrecursionlimit() + 10)


class Changed(Point):
    @property
    def x(self):
        return "changed"

    @x.setter
    def x(self, v):
        pass


class Grows:
    def __init__(self, p):
        p.k1 = 1
        p.k2 = p.k3 = p.k4 = p.k5 = p.k6 = p.k7 = 2


class Moves:
    def __init__(self, p):
        p.x, p.y = p.y, p.x


class Retypes:
    def __init__(self, p):
        p.__class__ = Same if type(p) is Point else Point


class Same(Point):
    pass


STR = "three"


def touch(p):
    p.x += 1
    return 1


class Defaults(unittest.TestCase):
    def test_rebound_defaults(self):
        class A:
            def __init__(self):
                self.x = 3

            def m(self, by=2, plus=0):
                return self.x * by + plus

        def f(a, n):
            out = []
            for i in range(n):
                if i == n - 2:
                    A.m.__defaults__ = (10, 1)
                if i == n - 1:
                    A.m.__defaults__ = (5,)
                try:
                    out.append(a.m())
                except TypeError:
                    out.append("type error")
            return out[-3:]

        self.assertEqual(f(A(), N), [6, 31, "type error"])

    def test_stored_default(self):
        class A:
            def m(self, items=(), n=1, s="a"):
                n += 1
                s = s + "b"
                items = [*items, n]
                return items, s

        def f(a, n):
            for _ in range(n):
                r = a.m()
                q = a.m((9,), s="z")
            return r, q

        self.assertEqual(f(A(), N), (([2], "ab"), ([9, 2], "zb")))

    def test_mutable_default_is_shared(self):
        class A:
            def m(self, seen=[]):
                seen.append(1)
                return seen

        def f(a, n):
            for _ in range(n):
                r = a.m()
            return len(r)

        self.assertEqual(f(A(), N), N)

    def test_default_object_lives(self):
        class D:
            alive = 0

            def __init__(self):
                D.alive += 1

            def __del__(self):
                D.alive -= 1

        class A:
            def m(self, d=D()):
                return d

        def f(a, n):
            for _ in range(n):
                r = a.m()
            return r

        r = f(A(), N)
        self.assertEqual(D.alive, 1)
        A.m.__defaults__ = None
        self.assertEqual(D.alive, 1)
        del r


class Finalized:
    log = []

    def __init__(self, k):
        self.k = k

    def __del__(self):
        Finalized.log.append(self.k)


class Returned(unittest.TestCase):
    def test_returned_local_moves(self):
        class A:
            def make(self, k):
                r = [k]
                r.append(k)
                return r

            def pick(self, k):
                r = Finalized(k)
                s = Finalized(-k)
                return r if k else s

        def f(a, n):
            out = []
            for i in range(n):
                r = a.make(i)
                out.append((sys.getrefcount(r), r[0]))
            return out

        a = A()
        got = f(a, N)
        self.assertEqual({c for c, _ in got[:5]}, {c for c, _ in got[-5:]})
        self.assertEqual([k for _, k in got], list(range(N)))
        Finalized.log.clear()

        def g(n):
            for i in range(1, n):
                a.pick(i)

        g(200)
        self.assertEqual(Finalized.log[:4], [-1, 1, -2, 2])
        self.assertEqual(len(Finalized.log), 398)

    def test_last_reference_stored_over(self):
        class Box:
            def __init__(self):
                self.v = None

            def put(self, v):
                self.v = v

        def f(n):
            b = Box()
            for i in range(n):
                b.put(Finalized(i))
                if len(Finalized.log) != i:
                    return i, len(Finalized.log)
            return "ok"

        Finalized.log.clear()
        self.assertEqual(f(N), "ok")


class Mixed(unittest.TestCase):
    """Integers and floats at the same operation."""

    def test_arithmetic(self):
        def f(a, b):
            return a + b, a - b, a * b, a < b, a == b, a >= b

        vals = [1, 2.5, -3, 0.0, -0.0, 2**53, 2.0**53, 2**53 + 1, 2**62,
                1e308, float("inf"), float("nan"), True, 2**70, 0]
        want = {}
        for i, a in enumerate(vals):
            for j, b in enumerate(vals):
                want[i, j] = (
                    a.__add__(b) if type(a) is type(b) else None)
        first = [[repr(f(a, b)) for b in vals] for a in vals]
        for _ in range(300):
            for a in vals[:5]:
                for b in vals[:5]:
                    f(a, b)
        again = [[repr(f(a, b)) for b in vals] for a in vals]
        self.assertEqual(first, again)
        for (i, j), w in want.items():
            if w is not None:
                self.assertEqual(repr(f(vals[i], vals[j])[0]), repr(w))
        self.assertEqual(f(2**53 + 1, 2.0**53)[3:], (False, False, True))
        self.assertEqual(f(2**53, 2.0**53)[3:], (False, True, True))
        nan = float("nan")
        self.assertEqual(f(nan, 1)[3:], (False, False, False))
        self.assertEqual(f(1, nan)[3:], (False, False, False))

    def test_accumulates_from_int(self):
        def f(xs):
            total = 0
            for x in xs:
                total += x * 2
                total = total - 0.5 if x > 1 else total
            return total

        for _ in range(50):
            self.assertEqual(f([1, 1, 1]), 6)
            self.assertIs(type(f([1, 1])), int)
            self.assertEqual(f([1, 2, 1.5]), 8.0)
            self.assertEqual(f([0.5] * 100), 100.0)

    def test_overflow_to_big(self):
        def f(a, n):
            for _ in range(n):
                a = a * 3 + 1
            return a

        want = 1
        for _ in range(60):
            want = want * 3 + 1
        for _ in range(100):
            self.assertEqual(f(1, 60), want)
            self.assertEqual(f(1.0, 3), 40.0)


class Unbound(unittest.TestCase):
    def check(self, f, n=400):
        for _ in range(n):
            try:
                f([1, 2])
            except UnboundLocalError:
                pass
            else:
                self.fail("no UnboundLocalError")

    def test_after_comprehension(self):
        def f(y):
            r = [x for x in y]
            return r, x
            x = 1

        self.check(f)

    def test_after_nested_comprehension(self):
        def f(y):
            r = [[x for x in y] for x in y]
            z = x
            x = r
            return z

        self.check(f)

    def test_after_except(self):
        def f(y):
            e = 1
            try:
                raise KeyError(e)
            except KeyError as e:
                y = e
            return e

        self.check(f)

    def test_after_del(self):
        def f(y):
            x = y
            for i in y:
                if i == 2:
                    del x
            return x

        self.check(f)

    def test_comprehension_restores(self):
        def f(y):
            x = "kept"
            r = [x for x in y]
            return r, x

        for _ in range(400):
            self.assertEqual(f([1, 2]), ([1, 2], "kept"))

    def test_loop_never_ran(self):
        def f(y):
            for v in y[:0]:
                pass
            return v

        self.check(f)

    def test_bound_on_one_side(self):
        def f(y):
            if len(y) == 3:
                x = 1
            return x

        self.check(f)
        for _ in range(100):
            self.assertEqual(f([1, 2, 3]), 1)

    def test_bound_in_try(self):
        def g():
            raise ValueError

        def f(y):
            try:
                x = g()
            except ValueError:
                pass
            return x

        self.check(f)


if __name__ == "__main__":
    unittest.main()
