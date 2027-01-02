"""Methods too long to run in line at first, called until they do.

Code that calls a long method often is compiled once more with the method's
body in line. Loops and callers that are running at the time move to the new
code, and nothing they compute may change: results, the order of effects,
errors and their tracebacks, and what a method rebound meanwhile does.
"""

import sys
import unittest

ROUNDS = 70000


class Point:
    def __init__(self, x, y, z):
        self.x = x
        self.y = y
        self.z = z
        self.seen = 0

    def step(self, other, k):
        x = self.x * k + other.x
        y = self.y * k + other.y
        z = self.z * k + other.z
        if x > 1000.0:
            x -= 1000.0
        if y > 1000.0:
            y -= 1000.0
        if z > 1000.0:
            z -= 1000.0
        self.x = x
        self.y = y
        self.z = z
        self.seen += 1
        return x + y + z

    def plain(self, other, k):
        # (As `step`, never in line: it takes surplus arguments.)
        return self.step(other, *(k,))


class Checked:
    def __init__(self):
        self.total = 0
        self.log = []

    def add(self, n, limit):
        before = self.total
        after = before + n
        if after > limit:
            self.log.append(before)
            after = after - limit
            if n < 0:
                raise ValueError(n, before)
        if n == -1:
            raise KeyError(before)
        self.total = after
        doubled = after * 2
        halved = doubled // 2
        return halved - before

    def grown(self, n):
        return self.add(n, 1 << 40)


class LongMethods(unittest.TestCase):
    def test_a_loop_moves_to_the_new_code(self):
        def run(p, q, n):
            total = 0.0
            for i in range(n):
                total += p.step(q, 0.5)
            return total

        p, q = Point(1.0, 2.0, 3.0), Point(0.25, 0.5, 0.75)
        a, b = Point(1.0, 2.0, 3.0), Point(0.25, 0.5, 0.75)
        want = 0.0
        for i in range(3 * ROUNDS):
            want += a.plain(b, 0.5)
        got = run(p, q, 2 * ROUNDS) + 0.0
        for i in range(10):
            got += run(p, q, ROUNDS // 10)
        self.assertEqual(p.seen, 3 * ROUNDS)
        self.assertEqual((p.x, p.y, p.z), (a.x, a.y, a.z))
        self.assertAlmostEqual(got, want, delta=abs(want) * 1e-9)

    def test_callers_without_a_loop(self):
        c = Checked()
        total = 0
        for i in range(2 * ROUNDS):
            total += c.grown(i & 7)
        self.assertEqual(c.total, total)
        self.assertEqual(c.log, [])

    def test_errors_come_from_the_method(self):
        c = Checked()

        def call(c, n, limit):
            return c.add(n, limit)

        caught = 0
        for i in range(2 * ROUNDS):
            n = -1 if i % 1000 == 999 else 1
            try:
                call(c, n, 1 << 30)
            except KeyError as e:
                caught += 1
                self.assertEqual(e.args, (c.total,))
                tb = e.__traceback__
                names = []
                while tb is not None:
                    names.append(tb.tb_frame.f_code.co_name)
                    tb = tb.tb_next
                self.assertEqual(
                    names,
                    ["test_errors_come_from_the_method", "call", "add"],
                )
        self.assertEqual(caught, 2 * ROUNDS // 1000)
        self.assertEqual(c.total, 2 * ROUNDS - caught)

    def test_a_method_rebound_in_the_loop(self):
        class Own(Checked):
            pass

        def other(self, n, limit):
            self.total += 1000
            return 1000

        def run(c, n):
            total = 0
            for i in range(n):
                if i == n - 5:
                    Own.add = other
                total += c.add(1, 1 << 40)
            return total

        c = Own()
        self.assertEqual(run(c, 2 * ROUNDS), 2 * ROUNDS - 5 + 5000)
        self.assertEqual(c.total, 2 * ROUNDS - 5 + 5000)
        del Own.add
        self.assertEqual(run(c, 100), 95 + 5000)

    def test_operators_and_properties(self):
        class V:
            __slots__ = ("a", "b", "c")

            def __init__(self, a, b, c):
                self.a, self.b, self.c = a, b, c

            def __add__(self, other):
                a = self.a + other.a
                b = self.b + other.b
                c = self.c + other.c
                if a > 100:
                    a -= 100
                if b > 100:
                    b -= 100
                if c > 100:
                    c -= 100
                return V(a, b, c)

            @property
            def size(self):
                a, b, c = self.a, self.b, self.c
                most = a if a > b else b
                if c > most:
                    most = c
                least = a if a < b else b
                if c < least:
                    least = c
                return most - least

        def run(v, w, n):
            sizes = 0
            for _ in range(n):
                v = v + w
                sizes += v.size
            return v, sizes

        v, sizes = run(V(0, 0, 0), V(1, 2, 3), 2 * ROUNDS)

        def at(k, n):
            return (n * k - 1) % 100 + 1

        n = 2 * ROUNDS
        self.assertEqual((v.a, v.b, v.c), (at(1, n), at(2, n), at(3, n)))
        cycle = [(at(1, i), at(2, i), at(3, i)) for i in range(1, 101)]
        self.assertEqual(
            sizes, sum(max(t) - min(t) for t in cycle) * (n // 100)
        )

    def test_the_frame_is_the_methods(self):
        class Deep(Checked):
            def where(self, n):
                a = n + 1
                b = a * 2
                c = b - n
                d = c + a
                e = d * 3
                f = e - b
                if n == self.total:
                    return sys._getframe().f_code.co_name, (a, b, c, d, e, f)
                self.total += 1
                return None

        d = Deep()

        def run(d, n):
            out = None
            for i in range(n):
                out = d.where(-1)
            d.total = 7
            return out, d.where(7)

        out, last = run(d, 2 * ROUNDS)
        self.assertIsNone(out)
        self.assertEqual(last, ("where", (8, 16, 9, 17, 51, 35)))


if __name__ == "__main__":
    unittest.main()
