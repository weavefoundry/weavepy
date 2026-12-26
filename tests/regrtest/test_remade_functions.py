"""Functions made again and again from one piece of code, each with its own
defaults, after the ones before them are gone: a new function often lies at
the address of an old one, and nothing compiled for the old one may answer
for it."""

import gc
import unittest

ROUNDS = 40
LOOPS = 400


def fresh(source, *names):
    # (New code objects each time: what one test's loops compiled to says
    # nothing of the next one's.)
    space = {}
    exec(compile(source, "<remade>", "exec"), space)
    return [space[n] for n in names]


METHOD = """
def make(value):
    class C:
        def m(self, x, d=value):
            return (x, d)
    return C

def run(objs, n):
    out = None
    for i in range(n):
        for o in objs:
            out = o.m(i)
    return out
"""

SMALL = """
def make(value):
    return type("C", (), {"m": lambda self, d=value: d})

def run(objs, n):
    out = None
    for i in range(n):
        out = [o.m() for o in objs]
    return out
"""

ARITH = """
def make(value):
    class C:
        def m(self, x, d=value):
            return x + d
    return C

def run(objs, n):
    total = 0
    for i in range(n):
        for o in objs:
            total += o.m(1)
    return total
"""

INIT = """
def make(value):
    class C:
        def __init__(self, x, d=value):
            self.x = x
            if d is not None:
                self.d = d
            else:
                self.d = "none"
    return C

def run(cls, n):
    out = None
    for i in range(n):
        out = cls(i)
    return out
"""

VALUES = [1, 2, 3.5, True, None, "text", (1, 2), 7, -0.0, 0.0, False, 1 << 70]


def same(a, b):
    return type(a) is type(b) and repr(a) == repr(b)


class RemadeFunctions(unittest.TestCase):
    def check(self, got, want, what):
        self.assertTrue(same(got, want), "%s: %r, not %r" % (what, got, want))

    def test_method_default(self):
        make, run = fresh(METHOD, "make", "run")
        for r in range(ROUNDS):
            value = VALUES[r % len(VALUES)]
            objs = [make(value)()]
            self.check(run(objs, LOOPS), (LOOPS - 1, value), "round %d" % r)
            del objs
            gc.collect()

    def test_method_default_without_collecting(self):
        # (The classes die in one collection or another, the functions of
        # several rounds at once.)
        make, run = fresh(METHOD, "make", "run")
        for r in range(ROUNDS * 2):
            objs = [make((r, k))() for k in range(3)]
            self.check(run(objs, LOOPS // 2), (LOOPS // 2 - 1, (r, 2)), r)

    def test_many_classes(self):
        for _ in range(4):
            make, run = fresh(SMALL, "make", "run")
            for r in range(ROUNDS // 2):
                objs = [make(100 * r + k)() for k in range(20)]
                want = [100 * r + k for k in range(20)]
                self.check(run(objs, LOOPS // 8), want, "round %d" % r)
                del objs
                gc.collect()

    def test_few_classes(self):
        for k in (1, 2, 3, 4, 5):
            make, run = fresh(SMALL, "make", "run")
            for r in range(ROUNDS // 2):
                objs = [make(100 * r + j)() for j in range(k)]
                want = [100 * r + j for j in range(k)]
                self.check(run(objs, LOOPS // 2), want, "%d, %d" % (k, r))
                del objs
                gc.collect()

    def test_arithmetic_on_the_default(self):
        make, run = fresh(ARITH, "make", "run")
        for r in range(ROUNDS):
            value = [r, r + 0.5, r % 2 == 0][r % 3]
            objs = [make(value)()]
            self.check(run(objs, LOOPS), sum([1 + value] * LOOPS), value)
            del objs
            gc.collect()

    def test_constructor_default(self):
        make, run = fresh(INIT, "make", "run")
        for r in range(ROUNDS):
            value = VALUES[r % len(VALUES)]
            cls = make(value)
            o = run(cls, LOOPS)
            self.assertEqual(o.x, LOOPS - 1)
            self.check(o.d, "none" if value is None else value, r)
            del cls, o
            gc.collect()

    def test_method_replaced_on_one_class(self):
        make, run = fresh(METHOD, "make", "run")
        cls = make(0)
        objs = [cls()]
        for r in range(ROUNDS):
            cls.m = make(r).__dict__["m"]
            gc.collect()
            self.check(run(objs, LOOPS), (LOOPS - 1, r), r)

    def test_constructor_replaced_on_one_class(self):
        make, run = fresh(INIT, "make", "run")
        cls = make(0)
        for r in range(ROUNDS):
            cls.__init__ = make(r + 0.25).__dict__["__init__"]
            gc.collect()
            self.check(run(cls, LOOPS).d, r + 0.25, r)

    def test_defaults_rebound(self):
        make, run = fresh(METHOD, "make", "run")
        for r in range(ROUNDS):
            cls = make(r)
            objs = [cls()]
            self.check(run(objs, LOOPS), (LOOPS - 1, r), r)
            cls.m.__defaults__ = (-r - 1,)
            self.check(run(objs, LOOPS), (LOOPS - 1, -r - 1), r)
            del cls, objs
            gc.collect()


if __name__ == "__main__":
    unittest.main()
