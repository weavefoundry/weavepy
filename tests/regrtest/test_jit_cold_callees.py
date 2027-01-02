"""Loops that get hot before the functions they call do."""
import sys
import unittest


def make(source, name):
    """A fresh function each time: new code, with nothing counted yet."""
    space = {"__name__": "made"}
    exec(source, space)
    return space[name], space


SOMETIMES = """
def sq(x):
    return x * x + 1

def loop(n, step):
    t = 0
    for i in range(n):
        if i % step == 0:
            t += sq(i)
        t += i
    return t
"""


class ColdCallees(unittest.TestCase):
    def test_called_on_some_iterations(self):
        for step in (1, 2, 3, 4, 7, 50, 1000):
            loop, _ = make(SOMETIMES, "loop")
            want = sum(i * i + 1 for i in range(0, 5000, step)) + sum(range(5000))
            for _ in range(3):
                self.assertEqual(loop(5000, step), want)

    def test_never_called(self):
        loop, _ = make(SOMETIMES, "loop")
        self.assertEqual(loop(1, 5), 1)
        self.assertEqual(loop(3000, 10**6), sum(range(3000)) + 1)

    def test_argument_types_change(self):
        loop, space = make("""
def add(a, b):
    return a + b

def loop(xs):
    out = []
    t = xs[0]
    for x in xs[1:]:
        t = add(t, x)
    return t
""", "loop")
        self.assertEqual(loop(list(range(3000))), sum(range(3000)))
        self.assertEqual(loop([0.5] * 2000), 1000.0)
        self.assertEqual(loop(["a"] * 2000), "a" * 2000)
        self.assertEqual(loop([2**62] * 1000), 2**62 * 1000)
        self.assertEqual(loop([(1,)] * 100), (1,) * 100)
        with self.assertRaises(TypeError):
            loop([1] * 500 + ["a"])

    def test_callee_rebound_inside_the_loop(self):
        for at in (5, 40, 60, 100, 400, 1500):
            loop, space = make("""
def f(x):
    return x + 1

def g(x):
    return x * 10

def loop(n, at):
    global f
    t = 0
    for i in range(n):
        if i == at:
            f = g
        t += f(i)
    return t
""", "loop")
            want = sum(i + 1 for i in range(at)) + sum(i * 10 for i in range(at, 2000))
            self.assertEqual(loop(2000, at), want)
            self.assertEqual(loop(2000, -1), sum(i * 10 for i in range(2000)))

    def test_callee_code_replaced(self):
        loop, space = make(SOMETIMES, "loop")
        loop(70, 1)
        space["sq"].__code__ = (lambda x: -x).__code__
        self.assertEqual(loop(3000, 1), 0)

    def test_callee_raises(self):
        for at in (3, 45, 70, 300, 2500):
            loop, _ = make("""
def check(x, at):
    if x == at:
        raise ValueError(x)
    return x

def loop(n, at):
    t = 0
    for i in range(n):
        t += check(i, at)
    return t
""", "loop")
            # (assertRaises would drop the traceback.)
            try:
                loop(3000, at)
            except ValueError as e:
                caught = e
            else:
                self.fail("ValueError not raised")
            self.assertEqual(caught.args, (at,))
            tb = caught.__traceback__
            names = []
            while tb is not None:
                names.append((tb.tb_frame.f_code.co_name, tb.tb_lineno))
                tb = tb.tb_next
            self.assertEqual(names[1:], [("loop", 10), ("check", 4)])
            self.assertEqual(loop(3000, -1), sum(range(3000)))

    def test_callee_of_a_callee(self):
        loop, _ = make("""
def sq(x):
    return x * x

def both(a, b):
    return sq(a) + sq(b)

def loop(n):
    t = 0
    for i in range(n):
        if i & 1:
            t += both(i, 3)
    return t
""", "loop")
        want = sum(i * i + 9 for i in range(1, 4000, 2))
        for _ in range(3):
            self.assertEqual(loop(4000), want)

    def test_methods(self):
        run, space = make("""
class Vector:
    def __init__(self, x, y):
        self.x = x
        self.y = y

    def dot(self, other):
        return self.x * other.x + self.y * other.y

class Scaled(Vector):
    def dot(self, other):
        return 2 * Vector.dot(self, other)

def run(a, b, n):
    t = 0.0
    for i in range(n):
        if i & 3 == 0:
            t += a.dot(b)
    return t
""", "run")
        a, b = space["Vector"](1.5, 2.0), space["Vector"](2.0, 0.5)
        self.assertEqual(run(a, b, 4000), 4000.0)
        self.assertEqual(run(space["Scaled"](1.5, 2.0), b, 4000), 8000.0)
        space["Vector"].dot = lambda self, other: 1.0
        self.assertEqual(run(a, b, 4000), 1000.0)

    def test_deep_recursion_from_a_loop(self):
        loop, _ = make("""
def down(n):
    return 0 if n == 0 else 1 + down(n - 1)

def loop(n, depth):
    t = 0
    for i in range(n):
        if i % 5 == 0:
            t += down(depth)
    return t
""", "loop")
        self.assertEqual(loop(2000, 20), 400 * 20)
        with self.assertRaises(RecursionError):
            loop(2000, sys.getrecursionlimit() + 10)
        self.assertEqual(loop(500, 20), 100 * 20)

    def test_profile_sees_every_call(self):
        loop, _ = make(SOMETIMES, "loop")
        seen = []

        def profile(frame, event, arg):
            if event == "call" and frame.f_code.co_name == "sq":
                seen.append(frame.f_locals["x"])

        loop(60, 2)
        sys.setprofile(profile)
        try:
            loop(500, 2)
        finally:
            sys.setprofile(None)
        self.assertEqual(seen, list(range(0, 500, 2)))


if __name__ == "__main__":
    unittest.main()
