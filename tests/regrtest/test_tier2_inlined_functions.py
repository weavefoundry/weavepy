"""Loops whose calls of small functions compile into the loop: each result
must be the one the ordinary call gives, whatever the function does with its
arguments and whatever becomes of it while the loop runs."""

import sys
import unittest


def ratio(i, j):
    return 1.0 / ((i + j) * (i + j + 1) // 2 + i + 1)


def clamp(x, lo, hi):
    if x < lo:
        return lo
    if x > hi:
        return hi
    return x


def step(x, by=3):
    x = x * 2
    x -= by
    return x


def sign(x):
    return -1 if x < 0 else 1 if x > 0 else 0


def cube(x):
    return x * x * x


def share(x, n):
    return x // n


def flag(x, y):
    return x < y and not x == 3


def outer(x):
    return cube(x) + sign(x)


def poly(x):
    return x * x * 3 + x * 2 + 1


def scaled(x, by=0.5, up=False):
    return x * by if up else x + by


def looped(x):
    n = 0
    while x > 0:
        x -= 7
        n += 1
    return n


N = 4000


class TestResults(unittest.TestCase):
    def test_floats(self):
        def run(n):
            t = 0.0
            for i in range(n):
                for j in range(8):
                    t += ratio(i, j)
            return t

        def plain(n):
            t = 0.0
            for i in range(n):
                for j in range(8):
                    t += 1.0 / ((i + j) * (i + j + 1) // 2 + i + 1)
            return t

        for n in (3, 50, N):
            self.assertEqual(run(n), plain(n))

    def test_branches(self):
        def run(n):
            t = 0
            for i in range(n):
                t += clamp(i, 10, 2000) * sign(i - 100)
            return t

        self.assertEqual(
            run(N),
            sum(min(max(i, 10), 2000) * ((i > 100) - (i < 100))
                for i in range(N)),
        )

    def test_assigned_parameters_leave_the_arguments(self):
        def run(n):
            t = 0
            for i in range(n):
                k = i
                t += step(k) + step(k, 5) + step(by=1, x=k)
                t += k
            return t

        self.assertEqual(
            run(N), sum(6 * i - 9 + i for i in range(N)))

    def test_booleans(self):
        def run(n):
            t = 0
            for i in range(n):
                if flag(i % 7, 5):
                    t += 1
            return t

        self.assertEqual(run(N), sum(i % 7 in (0, 1, 2, 4) for i in range(N)))

    def test_nested_and_looping_functions(self):
        def run(n):
            t = 0
            for i in range(n):
                t += outer(i) + looped(i % 30)
            return t

        self.assertEqual(
            run(N),
            sum(i ** 3 + (i > 0) + (i % 30 + 6) // 7 for i in range(N)),
        )

    def test_mixed_argument_types(self):
        def run(xs):
            out = []
            for x in xs:
                out.append(clamp(x, 0, 9))
            return out

        xs = list(range(N)) + [2.5, True, -1, 10 ** 30, -0.5]
        want = [min(x, 9) for x in range(N)] + [2.5, True, 0, 9, 0]
        got = run(xs)
        self.assertEqual(got, want)
        self.assertEqual([type(v) for v in got], [type(v) for v in want])


    def test_one_function_given_several_types(self):
        def run(n):
            a = 0
            b = 0.0
            c = 0
            for i in range(n):
                a += poly(i)
                b += poly(i * 0.5)
                c += poly(i > 5)
            return a, b, c

        got = run(N)
        b = 0.0
        for i in range(N):
            h = i * 0.5
            b += h * h * 3 + h * 2 + 1
        want = (
            sum(i * i * 3 + i * 2 + 1 for i in range(N)),
            b,
            sum(6 if i > 5 else 1 for i in range(N)),
        )
        self.assertEqual(got, want)
        self.assertEqual([type(v) for v in got], [int, float, int])

    def test_floats_for_a_function_of_whole_constants(self):
        def run(x, n):
            t = 0.0
            for i in range(n):
                t += poly(x)
                x += 0.25
            return t

        def plain(x, n):
            t = 0.0
            for i in range(n):
                t += x * x * 3 + x * 2 + 1
                x += 0.25
            return t

        for _ in range(3):
            self.assertEqual(run(1.5, N), plain(1.5, N))

    def test_defaults(self):
        def run(n):
            t = 0.0
            for i in range(n):
                t += scaled(i) + scaled(i, 2) + scaled(i, up=True)
                t += scaled(i, up=i > 7, by=3)
            return t

        want = 0.0
        for i in range(N):
            want += i + 0.5 + (i + 2) + i * 0.5
            want += i * 3 if i > 7 else i + 3
        self.assertEqual(run(N), want)
        old = scaled.__defaults__
        scaled.__defaults__ = (1.5, True)
        try:
            want = 0.0
            for i in range(N):
                want += i * 1.5 + i * 2 + i * 1.5
                want += i * 3 if i > 7 else i + 3
            self.assertEqual(run(N), want)
        finally:
            scaled.__defaults__ = old

    def test_nan_and_signed_zero(self):
        def run(x, n):
            t = 0
            for i in range(n):
                t += clamp(x, -1.0, 1.0) == x
            return t, clamp(x, -1.0, 1.0)

        n, v = run(float("nan"), N)
        self.assertEqual(n, 0)
        self.assertNotEqual(v, v)
        n, v = run(-0.0, N)
        self.assertEqual((n, str(v)), (N, "-0.0"))


class TestMisses(unittest.TestCase):
    def test_overflow_gives_a_wide_integer(self):
        def run(start, n):
            top = 0
            x = start
            for _ in range(n):
                top = cube(x)
                x += 1
            return top

        self.assertEqual(run(1, N), N ** 3)
        big = 2 ** 21 - 50
        self.assertEqual(run(big, 100), (big + 99) ** 3)

    def test_zero_divisor(self):
        def run(n):
            t = 0
            for i in range(n):
                t += share(1000, n - 1 - i)
            return t

        # (`assertRaises` would clear the traceback.)
        names = []
        try:
            run(N)
        except ZeroDivisionError as e:
            tb = e.__traceback__
            while tb is not None:
                names.append(tb.tb_frame.f_code.co_name)
                tb = tb.tb_next
        self.assertEqual(names[-2:], ["run", "share"])

    def test_floor_division_rounds_down(self):
        def run(n):
            t = 0
            for i in range(-n, n):
                t += share(i, 7)
            return t

        self.assertEqual(run(N), sum(i // 7 for i in range(-N, N)))


class TestChanges(unittest.TestCase):
    def test_rebound_during_the_loop(self):
        g = {}
        exec(
            "def f(x):\n    return x + 1\n"
            "def g(x):\n    return x + 2\n"
            "def swap():\n    global f\n    f = g\n"
            "def run(n, at):\n"
            "    t = 0\n"
            "    for i in range(n):\n"
            "        if i == at:\n"
            "            swap()\n"
            "        t += f(i)\n"
            "    return t\n", g)
        self.assertEqual(g["run"](N, -1), sum(range(N)) + N)
        self.assertEqual(g["run"](N, 3000), sum(range(N)) + N + N - 3000)

    def test_new_code_and_defaults(self):
        def f(x, k=1):
            return x + k

        def g(x, k=1):
            return x * k

        ns = {"f": f}
        exec("def run(n):\n    t = 0\n    for i in range(n):\n"
             "        t += f(i)\n    return t\n", ns)
        run = ns["run"]
        self.assertEqual(run(N), sum(range(N)) + N)
        f.__defaults__ = (5,)
        self.assertEqual(run(N), sum(range(N)) + 5 * N)
        f.__code__ = g.__code__
        self.assertEqual(run(N), sum(range(N)) * 5)

    def test_traced_calls_are_reported(self):
        def run(n):
            t = 0
            for i in range(n):
                t += cube(i)
            return t

        run(N)
        seen = []

        def tracer(frame, event, arg):
            if event == "call":
                seen.append(frame.f_code.co_name)

        old = sys.gettrace()
        sys.settrace(tracer)
        try:
            run(5)
        finally:
            sys.settrace(old)
        self.assertEqual(seen, ["run"] + ["cube"] * 5)

    def test_profile_set_in_the_loop(self):
        seen = []

        def prof(frame, event, arg):
            if event == "call":
                seen.append(frame.f_code.co_name)

        def run(n, at):
            t = 0
            for i in range(n):
                if i == at:
                    sys.setprofile(prof)
                t += cube(i)
            return t

        run(N, -1)
        old = sys.getprofile()
        try:
            run(N, N - 3)
        finally:
            sys.setprofile(old)
        self.assertEqual(seen.count("cube"), 3)

    def test_recursion_limit_still_counts_the_call(self):
        ns = {"cube": cube}
        exec("def leaf(d):\n"
             "    t = 0\n"
             "    for i in range(40):\n"
             "        t += cube(i)\n"
             "    return t + (down(d - 1) if d else 0)\n"
             "def down(d):\n"
             "    return leaf(d)\n", ns)
        one = sum(i ** 3 for i in range(40))
        for _ in range(60):
            ns["down"](2)
        self.assertEqual(ns["down"](100), 101 * one)
        with self.assertRaises(RecursionError):
            ns["down"](10 ** 7)
        self.assertEqual(ns["down"](3), 4 * one)


if __name__ == "__main__":
    unittest.main()
