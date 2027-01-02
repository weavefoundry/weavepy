"""Calls that a small function makes while it runs as part of its caller.

A function small enough is compiled into the functions that call it, and a
call it makes of a bigger one goes straight to that one's compiled code. What
the callee sees of its callers, and what they see of it, is as it would be
with a frame each.
"""

import gc
import sys
import unittest
import weakref

N = 1500


def big(x, y=1, *, k=0):
    """Too long to run in line."""
    t = 0
    for i in range(3):
        t += (x + i) * y
        if t > 1 << 60:
            t = -t
        elif t < -(1 << 60):
            t = -t + 1
    a = [x, y, k]
    a.reverse()
    b = {1: a, 2: t}
    return b[2] + a[0] + len(b)


def expected(x, y=1, k=0):
    return sum((x + i) * y for i in range(3)) + k + 2


class Shape:
    def __init__(self, n):
        self.n = n
        self.log = 0

    def area(self):
        return self.work() + 1

    def twice(self):
        return self.area() + self.area()

    def with_default(self):
        return big(self.n)

    def with_two(self):
        return big(self.n, 3)

    def with_keyword(self):
        return big(self.n, k=5)

    def bump(self):
        self.log += 1
        self.work()
        self.log += 1
        return self.log


class Square(Shape):
    def work(self):
        r = 0
        for i in (1, 2, 3):
            r += self.n * i
        s = [r, self.n]
        s.append(r)
        return s[0] + s[2] + len(s)


class Round(Shape):
    def work(self):
        r = 0
        for i in (3, 4):
            r += self.n - i
        s = (r, self.n, r)
        return s[1] * 2 + len(s) + r


class Results(unittest.TestCase):
    def test_one_class(self):
        s = Square(4)
        for _ in range(N):
            self.assertEqual(s.area(), 52)

    def test_two_classes(self):
        shapes = [Square(4), Round(7)]
        t = 0
        for i in range(N):
            t += shapes[i & 1].area()
        self.assertEqual(t, (N // 2) * (52 + 25))

    def test_nested(self):
        s = Square(4)
        t = 0
        for _ in range(N):
            t += s.twice()
        self.assertEqual(t, N * 104)

    def test_arguments(self):
        for i in range(N):
            s = Shape(i)
            self.assertEqual(s.with_default(), expected(i))
            self.assertEqual(s.with_two(), expected(i, 3))
            self.assertEqual(s.with_keyword(), expected(i, 1, 5))

    def test_stores_around_the_call(self):
        s = Square(2)
        for _ in range(N):
            s.bump()
        self.assertEqual(s.log, 2 * N)

    def test_new_default(self):
        def callee(x, y=1):
            t = 0
            for i in range(2):
                t += x * y
            return [t, x, y][0]

        def caller(x):
            return callee(x) + 1

        def run(n):
            t = 0
            for i in range(n):
                t += caller(i)
            return t

        run(N)
        self.assertEqual(run(10), 2 * 45 + 10)
        callee.__defaults__ = (3,)
        self.assertEqual(run(10), 6 * 45 + 10)

    def test_new_code(self):
        def callee(x):
            t = 0
            for i in range(2):
                t += x
            return [t, x][0]

        def other(x):
            t = 0
            for i in range(3):
                t += x
            return [t, x][0]

        def caller(x):
            return callee(x) + 1

        def run(n):
            t = 0
            for i in range(n):
                t += caller(i)
            return t

        run(N)
        callee.__code__ = other.__code__
        self.assertEqual(run(10), 3 * 45 + 10)

    def test_closure(self):
        seen = []

        def callee(x):
            for i in range(2):
                seen.append(x)
            return [len(seen), x][0]

        def caller(x):
            return callee(x) + 1

        t = 0
        for i in range(N):
            t = caller(i)
        self.assertEqual(t, 2 * N + 1)
        self.assertEqual(seen[-1], N - 1)

    def test_not_a_function(self):
        def caller(f, x):
            return f(x) + 1

        def plain(x):
            t = 0
            for i in range(2):
                t += x
            return [t][0]

        class Callable:
            def __call__(self, x):
                return plain(x) + 100

        class Number(int):
            pass

        fs = [plain, Callable(), Number, abs, lambda x: -x]
        want = [5, 105, 3, 3, -1]
        for i in range(5 * N):
            self.assertEqual(caller(fs[i % 5], 2), want[i % 5])


class Wrong(Exception):
    pass


def picky(x):
    t = 0
    for i in range(2):
        t += x
    if x % 97 == 96:
        raise Wrong(x)
    return [t, x][0]


def asks(x):
    return picky(x) + 1


def asks_twice(x):
    return asks(x) + asks(x)


class Errors(unittest.TestCase):
    def test_caught_outside(self):
        good = bad = 0
        for i in range(N):
            try:
                good += asks(i)
            except Wrong as e:
                self.assertEqual(e.args, (i,))
                bad += 1
        self.assertEqual(bad, sum(i % 97 == 96 for i in range(N)))
        self.assertEqual(good, sum(2 * i + 1 for i in range(N) if i % 97 != 96))

    def test_traceback(self):
        names = None
        for i in range(N):
            try:
                asks_twice(i)
            except Wrong as e:
                names = []
                tb = e.__traceback__
                while tb is not None:
                    names.append(tb.tb_frame.f_code.co_name)
                    tb = tb.tb_next
                self.assertEqual(
                    names, ["test_traceback", "asks_twice", "asks", "picky"]
                )
        self.assertIsNotNone(names)

    def test_too_few_arguments(self):
        def callee(a, b):
            t = 0
            for i in range(2):
                t += a
            return [t][0]

        def caller(f, x):
            return f(x)

        for i in range(N):
            with self.assertRaises(TypeError):
                caller(callee, i)

    def test_recursion(self):
        def down(n):
            t = 0
            for i in range(1):
                t += n
            return step(n) if n >= 0 else [t][0]

        def step(n):
            return down(n + 1)

        for _ in range(3):
            with self.assertRaises(RecursionError):
                step(0)

    def test_depth_is_given_back(self):
        def leaf(n):
            t = 0
            for i in range(1):
                t += n
            return down(n - 1) if n else [t][0]

        def down(n):
            return leaf(n)

        limit = sys.getrecursionlimit()
        for _ in range(4 * limit):
            self.assertEqual(down(20), 0)


class Frames(unittest.TestCase):
    def test_callee_sees_its_callers(self):
        seen = []

        def callee(x):
            for i in range(1):
                pass
            if x % 500 == 499:
                f = sys._getframe()
                row = []
                for _ in range(4):
                    row.append((f.f_code.co_name, f.f_locals.get("x")))
                    f = f.f_back
                seen.append(row)
            return [x][0]

        def middle(x):
            return callee(x + 1) + 1

        def outer(x):
            return middle(x + 1) + 1

        def run(n):
            x = -1
            t = 0
            for i in range(n):
                t += outer(i)
            return t

        run(N)
        self.assertEqual(len(seen), N // 500)
        for k, row in enumerate(seen):
            x = 500 * k + 499
            self.assertEqual(
                row,
                [("callee", x), ("middle", x - 1), ("outer", x - 2), ("run", -1)],
            )

    def test_method_replaced_while_it_runs(self):
        class T:
            def small(self, x):
                return change(self, x) + 1

        def change(self, x):
            for i in range(1):
                pass
            if x == N - 1:
                del T.small
                gc.collect()
            return [x][0]

        t = T()
        s = 0
        for i in range(N):
            s += t.small(i)
        self.assertEqual(s, N * (N - 1) // 2 + N)
        self.assertFalse(hasattr(t, "small"))

    def test_generator_callee(self):
        def callee(x):
            for i in range(2):
                yield x + i

        def caller(x):
            return callee(x)

        t = 0
        for i in range(N):
            for v in caller(i):
                t += v
        self.assertEqual(t, 2 * (N * (N - 1) // 2) + N)


class Finalizers(unittest.TestCase):
    """An object that the callee was the last to hold."""

    def test_del(self):
        gone = []

        class Dies:
            def __init__(self, x):
                self.x = x

            def __del__(self):
                gone.append(self.x)

        def callee(x):
            d = Dies(x)
            for i in range(1):
                pass
            return [d.x][0]

        def middle(x):
            return callee(x) + 1

        def outer(x):
            r = middle(x)
            return r, len(gone)

        for i in range(N):
            self.assertEqual(outer(i), (i + 1, i + 1))
        self.assertEqual(gone, list(range(N)))

    def test_weakref_callback(self):
        gone = []
        refs = {}

        class Plain:
            pass

        def callee(x):
            d = Plain()
            refs[x] = weakref.ref(d, lambda r, x=x: gone.append(x))
            for i in range(1):
                pass
            return [x][0]

        def middle(x):
            return callee(x) + 1

        def outer(x):
            r = middle(x)
            return r, len(gone)

        for i in range(N):
            self.assertEqual(outer(i), (i + 1, i + 1))
        self.assertEqual(gone, list(range(N)))

    def test_early_return_body(self):
        """The callee's opening test runs in line, its rest doesn't."""
        gone = []

        class Dies:
            def __init__(self, x):
                self.x = x

            def __del__(self):
                gone.append(self.x)

        def callee(d, x):
            if d is None:
                return 0
            d = None
            t = 0
            for i in range(3):
                t += x
                if t < 0:
                    t = -t
            a = [t, x]
            a.reverse()
            b = {1: a}
            c = (b, a, t)
            return c[1][0]

        def middle(x):
            return callee(Dies(x) if x & 1 else None, x) + 1

        def outer(x):
            r = middle(x)
            return r, len(gone)

        for i in range(N):
            odd = i & 1
            self.assertEqual(outer(i), ((i if odd else 0) + 1, (i + 1) // 2))
        self.assertEqual(gone, list(range(1, N, 2)))


if __name__ == "__main__":
    unittest.main()
