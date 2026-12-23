"""Containers held in attributes, methods run in line, stepped ranges and
loops entered late: what a compiled loop must notice while it runs."""

import array
import sys
import threading
import unittest

N = 6000


class Box:
    def __init__(self, xs):
        self.xs = xs
        self.n = len(xs)
        self.total = 0
        self.scale = 2

    def get(self, i):
        return self.xs[i]

    def put(self, i, v):
        self.xs[i] = v

    def bump(self, i, v):
        self.xs[i] += v

    def clamp(self, i):
        if i < 0:
            return 0
        if i >= self.n:
            return self.n - 1
        return i

    def checked(self, i):
        if i >= self.n:
            raise IndexError("no item %d of %d" % (i, self.n))
        return self.xs[i] * self.scale

    def tally(self, v):
        self.total += v
        return self.total

    def swap(self, xs):
        self.xs = xs


class Slotted:
    __slots__ = ("xs", "n")

    def __init__(self, xs):
        self.xs = xs
        self.n = len(xs)

    def get(self, i):
        return self.xs[i]


class Holder:
    def __init__(self, box):
        self.box = box


class SteppedRanges(unittest.TestCase):
    def test_steps(self):
        def up(a, b, s):
            t = 0
            last = None
            for i in range(a, b, s):
                t += i
                last = i
            return t, last

        for a, b, s in [(0, 40000, 3), (5, 40000, 7), (40000, 0, -3),
                        (39999, -1, -1), (0, 0, 5), (0, 1, 5), (1, 0, 5),
                        (0, -1, -5), (-20000, 20000, 11),
                        (20000, -20000, -11)]:
            items = list(range(a, b, s))
            want = (sum(items), items[-1] if items else None)
            for _ in range(3):
                self.assertEqual(up(a, b, s), want, (a, b, s))

    def test_near_the_ends(self):
        top = 2**63 - 1

        def walk(a, b, s):
            out = []
            for i in range(a, b, s):
                out.append(i)
            return out

        for _ in range(30):
            walk(0, 3000, 7)
            walk(3000, 0, -7)
        self.assertEqual(walk(top - 10, top, 4), [top - 10, top - 6, top - 2])
        self.assertEqual(walk(-top + 10, -top - 1, -4),
                         [-top + 10, -top + 6, -top + 2])
        self.assertEqual(walk(top - 3, top + 9, 4), [top - 3, top + 1, top + 5])
        self.assertEqual(walk(0, top, top - 1), [0, top - 1])
        self.assertEqual(walk(0, -top, -top + 1), [0, -top + 1])

    def test_a_step_of_zero(self):
        def f(s):
            t = 0
            for j in range(300):
                for i in range(0, 30, s):
                    t += i
            return t

        for _ in range(20):
            self.assertEqual(f(3), 300 * sum(range(0, 30, 3)))
        with self.assertRaises(ValueError):
            f(0)
        self.assertEqual(f(-1), 0)

    def test_leaving(self):
        def f(stop, bad):
            seen = 0
            try:
                for i in range(0, 90000, 3):
                    seen += 1
                    if i == stop:
                        break
                    if i == bad:
                        raise KeyError(i)
                else:
                    return "end", i, seen
                return "break", i, seen
            except KeyError as e:
                return "raise", e.args[0], seen

        for _ in range(3):
            self.assertEqual(f(-1, -1), ("end", 89997, 30000))
            self.assertEqual(f(60000, -1), ("break", 60000, 20001))
            self.assertEqual(f(-1, 66000), ("raise", 66000, 22001))


class AttributeContainers(unittest.TestCase):
    def test_rebound_directly(self):
        def f(b, other, at):
            t = 0
            for i in range(N):
                if i == at:
                    b.xs = other
                t += b.xs[i % 10]
            return t

        for at in (N, 0, 1, N // 2, N - 1):
            b = Box([1] * 10)
            self.assertEqual(f(b, [5] * 10, at), at + 5 * (N - at))

    def test_rebound_by_others(self):
        def f(b, alias, how, at, other):
            t = 0
            for i in range(N):
                if i == at:
                    if how == 0:
                        alias.xs = other
                    elif how == 1:
                        alias.swap(other)
                    elif how == 2:
                        setattr(alias, "xs", other)
                    elif how == 3:
                        alias.__dict__["xs"] = other
                    else:
                        alias.__dict__.update(xs=other)
                t += b.xs[i % 10]
            return t

        for _ in range(2):
            for how in range(5):
                b = Box([1] * 10)
                self.assertEqual(f(b, b, how, N, [3] * 10), N)
                self.assertEqual(f(b, b, how, 4000, [3] * 10),
                                 4000 + 3 * (N - 4000), how)

    def test_the_middle_rebound(self):
        def f(h, other, at):
            t = 0
            for i in range(N):
                t += h.box.xs[i % 8]
                if i == at:
                    h.box = other
            return t

        for at in (-1, 0, 3000, N - 1):
            h = Holder(Box([2] * 8))
            n = N if at < 0 else at + 1
            self.assertEqual(f(h, Box([7] * 8), at), 2 * n + 7 * (N - n))

    def test_double_buffers(self):
        class Grid:
            def __init__(self, n):
                self.a = [0] * n
                self.b = [0] * n
                self.a[n // 2] = 1

            def step(self):
                a, b = self.a, self.b
                for i in range(1, len(a) - 1):
                    b[i] = (a[i - 1] + a[i] + a[i + 1]) % 1009
                self.a, self.b = self.b, self.a

            def run(self, k):
                for _ in range(k):
                    for i in range(1, len(self.a) - 1):
                        self.b[i] = (self.a[i - 1] + self.a[i]
                                     + self.a[i + 1]) % 1009
                    self.a, self.b = self.b, self.a

        g, h = Grid(80), Grid(80)
        for _ in range(120):
            g.step()
        h.run(120)
        row = [0] * 80
        row[40] = 1
        for _ in range(120):
            row = [0] + [sum(row[i - 1:i + 2]) % 1009
                         for i in range(1, 79)] + [0]
        self.assertEqual(g.a, row)
        self.assertEqual(h.a, row)

    def test_kinds_changed(self):
        def f(b, n):
            t = 0
            for i in range(n):
                b.xs[i % 5] = b.xs[(i + 1) % 5] + 1
                t += 1
            return t

        b = Box([0, 1, 2, 3, 4])
        f(b, N)
        self.assertTrue(all(type(x) is int for x in b.xs))
        b.xs = [0.5, 1.5, 2.5, 3.5, 4.5]
        f(b, 5)
        self.assertEqual(b.xs, [2.5, 3.5, 4.5, 5.5, 3.5])
        b.xs = [2**63 - 1] * 5
        f(b, 5)
        self.assertEqual(b.xs, [2**63] * 4 + [2**63 + 1])
        b.xs = [1, 2, "x", 4, 5]
        with self.assertRaises(TypeError):
            f(b, 5)
        self.assertEqual(b.xs, [3, 2, "x", 4, 5])

    def test_an_element_replaced_by_another_kind(self):
        def f(b, at, v):
            out = 0
            for i in range(N):
                if i == at:
                    b.xs[3] = v
                x = b.xs[3]
                if x != 1:
                    out += 1
            return out, x

        for v in (1.5, None, "s", 2**70, True, [1]):
            b = Box([1] * 6)
            self.assertEqual(f(b, N, v), (0, 1))
            got = f(b, N - 50, v)
            self.assertEqual(got, (0 if v is True else 50, v))
            self.assertIs(type(got[1]), type(v))

    def test_lengths(self):
        def f(b, n):
            t = 0
            for i in range(n):
                b.xs.append(i)
                t += len(b.xs)
                if len(b.xs) > 20:
                    b.xs.pop()
                    t += b.xs[-1]
            return t, len(b.xs)

        xs, t = [], 0
        for i in range(N):
            xs = xs + [i]
            t += len(xs)
            if len(xs) > 20:
                xs = xs[:-1]
                t += xs[-1]
        for _ in range(3):
            self.assertEqual(f(Box([]), N), (t, 20))

    def test_shrunk(self):
        def f(b, at):
            t = 0
            for i in range(N):
                if i == at:
                    del b.xs[4:]
                t += b.xs[i % 8]
            return t

        self.assertEqual(f(Box([1] * 8), N), N)
        b = Box([1] * 8)
        with self.assertRaises(IndexError):
            f(b, 4004)
        self.assertEqual(b.xs, [1] * 4)

    def test_deleted(self):
        def f(b, at):
            t = 0
            for i in range(N):
                if i == at:
                    del b.xs
                t += b.xs[i % 4]
            return t

        self.assertEqual(f(Box([1] * 4), N), N)
        with self.assertRaises(AttributeError):
            f(Box([1] * 4), 5000)

    def test_buffers(self):
        def f(b, n):
            t = 0
            for i in range(n):
                b.xs[i & 7] = (b.xs[i & 7] + i) & 63
                t += b.xs[(i + 1) & 7]
            return t

        want = None
        for make in (list, bytearray, lambda v: array.array("i", v),
                     lambda v: array.array("Q", v),
                     lambda v: array.array("d", v)):
            b = Box(make([0] * 8))
            if getattr(b.xs, "typecode", "") == "d":
                with self.assertRaises(TypeError):
                    f(b, 10)
                continue
            got = f(b, N), list(b.xs)
            want = want or got
            self.assertEqual(got, want)
        b = Box(bytearray(8))
        b.xs[7] = 200
        with self.assertRaises(ValueError):
            for i in range(N):
                b.xs[7] += 1

    def test_buffer_kinds_in_turn(self):
        def f(b, xs, n):
            t = 0
            for i in range(n):
                t += b.xs[i & 3]
                if i & 511 == 511:
                    b.xs = xs[(i >> 9) % len(xs)]
            return t

        xs = [bytes([1, 2, 3, 4]), array.array("h", [-1, -2, -3, -4]),
              (5, 6, 7, 8), [9, 10, 11, 12], bytearray([13, 14, 15, 16]),
              [0.5] * 4]
        cur, want = [1] * 4, 0
        for i in range(N):
            want += list(cur)[i & 3]
            if i & 511 == 511:
                cur = xs[(i >> 9) % len(xs)]
        for _ in range(3):
            self.assertEqual(f(Box([1] * 4), xs, N), want)

    def test_another_thread(self):
        b = Box([1] * 10)
        go = threading.Event()

        def spin():
            n = 0
            while b.xs[0] == 1:
                n += 1
                if n == 20000:
                    go.set()
            return n

        out = []
        t = threading.Thread(target=lambda: out.append(spin()))
        t.start()
        go.wait(60)
        b.xs = [2] * 10
        t.join(60)
        self.assertFalse(t.is_alive())
        self.assertGreaterEqual(out[0], 20000)

    def test_a_property(self):
        class P:
            def __init__(self):
                self.calls = 0

            @property
            def xs(self):
                self.calls += 1
                return [self.calls]

        def f(p, n):
            t = 0
            for i in range(n):
                t += p.xs[0]
            return t

        self.assertEqual(f(Box([1]), N), N)
        p = P()
        self.assertEqual(f(p, 100), 5050)
        self.assertEqual(p.calls, 100)

    def test_slots_and_subclasses(self):
        class Loud(Box):
            def get(self, i):
                return -1

        def f(o, n):
            t = 0
            for i in range(n):
                t += o.get(i % 4)
            return t

        for _ in range(3):
            self.assertEqual(f(Slotted([1, 2, 3, 4]), N), N // 4 * 10)
            self.assertEqual(f(Box([1, 2, 3, 4]), N), N // 4 * 10)
            self.assertEqual(f(Loud([1, 2, 3, 4]), N), -N)


class MethodsInLine(unittest.TestCase):
    def test_errors_inside(self):
        def f(b, n):
            t = 0
            for i in range(n):
                t += b.get(i)
            return t

        b = Box(list(range(N)))
        self.assertEqual(f(b, N), N * (N - 1) // 2)
        names = []
        try:
            f(b, N + 1)
        except IndexError as e:
            tb = e.__traceback__
        while tb:
            names.append(tb.tb_frame.f_code.co_name)
            tb = tb.tb_next
        self.assertEqual(names[-2:], ["f", "get"])

    def test_raising(self):
        def f(b, n):
            t = 0
            for i in range(n):
                t += b.checked(i)
            return t

        b = Box([3] * N)
        self.assertEqual(f(b, N), 6 * N)
        with self.assertRaises(IndexError) as cm:
            f(b, N + 5)
        self.assertEqual(str(cm.exception), "no item %d of %d" % (N, N))

        def g(b, n):
            t = bad = 0
            for i in range(n):
                try:
                    t += b.checked(i % 12)
                except IndexError as e:
                    bad += len(str(e))
            return t, bad

        b = Box([3] * 10)
        for _ in range(3):
            self.assertEqual(g(b, 1200), (6000, 100 * (16 + 16)))

    def test_branches(self):
        def f(b, a, z):
            t = 0
            for i in range(a, z):
                t += b.xs[b.clamp(i)]
            return t

        b = Box(list(range(100)))
        want = sum(b.xs[min(max(i, 0), 99)] for i in range(-3000, 3000))
        for _ in range(3):
            self.assertEqual(f(b, -3000, 3000), want)

    def test_replaced(self):
        def f(b, at, change):
            t = 0
            for i in range(N):
                if i == at:
                    change(b)
                t += b.get(0)
            return t

        def fresh():
            class A(Box):
                def get(self, i):
                    return self.xs[i]
            return A([1])

        def shadow(b):
            b.get = lambda i: 10

        def patch(b):
            type(b).get = lambda self, i: 10

        def code(b):
            type(b).get.__code__ = (lambda self, i: 10).__code__

        def klass(b):
            class B(Box):
                def get(self, i):
                    return 10
            b.__class__ = B

        want = 4000 + 10 * (N - 4000)
        self.assertEqual(f(fresh(), N, None), N)
        self.assertEqual(f(fresh(), 4000, shadow), want)
        self.assertEqual(f(fresh(), 4000, klass), want)
        self.assertEqual(f(fresh(), 4000, code), want)
        self.assertEqual(f(fresh(), 4000, patch), want)

    def test_stores(self):
        def f(b, n):
            for i in range(n):
                b.put(i % 7, i)
                b.bump((i + 1) % 7, 2)
                b.tally(i)
            return b.total

        xs = [0] * 7
        for i in range(N):
            xs[i % 7] = i
            xs[(i + 1) % 7] += 2
        b = Box([0] * 7)
        self.assertEqual(f(b, N), N * (N - 1) // 2)
        self.assertEqual(b.xs, xs)
        b.total = 2**63 - 5
        self.assertEqual(f(b, 5), 2**63 + 5)
        b.total = 0.5
        self.assertEqual(f(b, 5), 10.5)

    def test_an_int_over_a_float(self):
        class C:
            def __init__(self):
                self.v = 0.5

            def set(self, v):
                self.v = v

        def f(c, vs):
            out = []
            for v in vs:
                c.set(v)
                out.append(c.v)
            return out

        c = C()
        f(c, [i * 0.5 for i in range(N)])
        got = f(c, [1.5, 2, True, 3.5, -0.0, 0])
        self.assertEqual([repr(x) for x in got],
                         ["1.5", "2", "True", "3.5", "-0.0", "0"])

    def test_the_receiver_as_an_argument(self):
        class V:
            def __init__(self, x):
                self.x = x

            def take(self, o):
                self.x = o.x + 1
                return self.x + o.x

        def f(v, w, n):
            t = 0
            for i in range(n):
                t += v.take(w)
            return t

        self.assertEqual(f(V(0), V(5), N), 11 * N)
        v = V(0)
        self.assertEqual(f(v, v, N), N * (N + 1))
        self.assertEqual(v.x, N)

    def test_division(self):
        class D:
            def __init__(self, k):
                self.k = k

            def div(self, x):
                return x // self.k + x % self.k

        def f(d, n):
            t = 0
            for i in range(-n, n):
                t += d.div(i)
            return t

        for k in (3, -7, 64):
            want = sum(sum(divmod(i, k)) for i in range(-N, N))
            self.assertEqual(f(D(k), N), want)
        with self.assertRaises(ZeroDivisionError):
            f(D(0), 10)

    def test_traced(self):
        lines = []

        def tracer(frame, event, arg):
            if frame.f_code.co_name == "get" and event == "call":
                lines.append(event)
            return None

        def f(b, at):
            t = 0
            for i in range(N):
                if i == at:
                    sys.settrace(tracer)
                t += b.get(0)
            sys.settrace(None)
            return t

        old = sys.gettrace()
        try:
            self.assertEqual(f(Box([1]), N), N)
            self.assertEqual(f(Box([1]), N - 10), N)
        finally:
            sys.settrace(old)
        self.assertEqual(len(lines), 10)


class LoopsEnteredLate(unittest.TestCase):
    """Functions whose first loops settle before a later one gets hot."""

    def test_a_later_loop(self):
        def f(n, m):
            seen = []
            for k in range(60):
                seen.append(k * 2)
            t = 0
            for i in range(n):
                for j in range(m):
                    t += (i * j) & 7
            return t, len(seen), seen[-1]

        want = sum((i * j) & 7 for i in range(60) for j in range(300))
        for _ in range(30):
            self.assertEqual(f(60, 300), (want, 60, 118))

    def test_leaving_the_inner_loop(self):
        def f(n, stop, bad):
            log = []
            for i in range(n):
                t = 0
                try:
                    for j in range(3000):
                        t += j
                        if j == stop + i:
                            break
                        if j == bad:
                            raise ValueError(t)
                    else:
                        t = -t
                except ValueError as e:
                    t = ("bad", e.args[0])
                log.append(t)
            return log

        whole = -sum(range(3000))
        for _ in range(3):
            self.assertEqual(f(40, 5000, 5000), [whole] * 40)
            self.assertEqual(f(40, 2000, 5000),
                             [sum(range(2001 + i)) for i in range(40)])
            self.assertEqual(f(40, 5000, 1000),
                             [("bad", sum(range(1001)))] * 40)

    def test_locals_of_every_kind(self):
        def f(n):
            words = "a b c".split()
            d = {}
            x = 0.0
            big = 2**70
            i = None
            for i in range(n):
                x += i * 0.25
            for w in words:
                d[w] = x
            while i > 0:
                i -= 1
                big += 1
            return words, d, x, big, i

        x = 0.25 * (N * (N - 1) // 2)
        want = (["a", "b", "c"], dict.fromkeys("abc", x), x,
                2**70 + N - 1, 0)
        for _ in range(20):
            self.assertEqual(f(N), want)

    def test_recursion(self):
        def f(depth, n):
            t = 0
            for i in range(n):
                t += i & 3
                if depth and i == n // 2:
                    t += f(depth - 1, n)
            return t

        one = sum(i & 3 for i in range(4000))
        for _ in range(4):
            self.assertEqual(f(6, 4000), 7 * one)

    def test_threads(self):
        def f(n):
            xs = [0] * 16
            for r in range(8):
                for i in range(n):
                    xs[i & 15] += i
            return xs

        want = [8 * sum(range(k, 4000, 16)) for k in range(16)]
        got = []
        ts = [threading.Thread(target=lambda: got.append(f(4000)))
              for _ in range(6)]
        for t in ts:
            t.start()
        for t in ts:
            t.join()
        self.assertEqual(got, [want] * 6)

    def test_many_live_values(self):
        def f(n):
            a, b, c, d, e, g = 1, 2, 3, 4, 5, 6
            p, q, r, s = 0.5, 1.5, 2.5, 3.5
            for i in range(n):
                for j in range(5):
                    for k in range(40):
                        a = (a + b) & 0xffff
                        b, c = c, a
                        p = p * 0.5 + q
                    d, e = e, d + 1
                q, r, s = r, s, q
                g ^= i
            return a, b, c, d, e, g, p, q, r, s

        def slow(n):
            v = dict(a=1, b=2, c=3, d=4, e=5, g=6, p=0.5, q=1.5, r=2.5, s=3.5)
            for i in range(n):
                for _ in range(5):
                    for _ in range(40):
                        v["a"] = (v["a"] + v["b"]) & 0xffff
                        v["b"], v["c"] = v["c"], v["a"]
                        v["p"] = v["p"] * 0.5 + v["q"]
                    v["d"], v["e"] = v["e"], v["d"] + 1
                v["q"], v["r"], v["s"] = v["r"], v["s"], v["q"]
                v["g"] ^= i
            return tuple(v.values())

        for n in (1, 2, 50, 51):
            self.assertEqual(f(n), slow(n))


class BoolLists(unittest.TestCase):
    def test_flags(self):
        def sieve(n):
            flags = [True] * n
            flags[0] = flags[1] = False
            for i in range(2, int(n ** 0.5) + 1):
                if flags[i]:
                    for j in range(i * i, n, i):
                        flags[j] = False
            return [i for i in range(n) if flags[i]], flags

        for _ in range(3):
            primes, flags = sieve(5000)
            self.assertEqual(len(primes), 669)
            self.assertTrue(all(type(x) is bool for x in flags))

    def test_mixed(self):
        def f(flags, v, n):
            t = 0
            for i in range(n):
                flags[i % 6] = v if i % 1000 == 999 else not flags[i % 6]
                t += flags[(i + 1) % 6] is True
            return t

        def slow(flags, v, n):
            t = 0
            for i in range(n):
                flags = list(flags)
                old = flags[i % 6]
                flags[i % 6] = v if i % 1000 == 999 else not old
                t += flags[(i + 1) % 6] is True
            return t, flags

        for v in (True, 1, 0, None, 0.0, "x"):
            flags = [False] * 6
            got = f(flags, v, 4000), flags
            want = slow([False] * 6, v, 4000)
            self.assertEqual(got, want)
            self.assertEqual([type(x) for x in flags],
                             [type(x) for x in want[1]])


if __name__ == "__main__":
    unittest.main()
