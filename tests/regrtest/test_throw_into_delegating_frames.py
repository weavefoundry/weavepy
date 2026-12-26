"""A throw into a delegating generator, made while its callers wait on a
native call, keeps the frame stack in order.

The callers reach the throw through a native function that calls back
into Python (contextvars.Context.run, as asyncio's handles do, and
functools.reduce). The inner generator walks the stack while the throw
runs, and afterwards the caller clears the frames of a traceback that
includes its own frame, which must be refused for the running frame, not
wipe its locals.
"""

import contextvars
import functools
import sys
import time
import traceback
import unittest


def inner():
    try:
        yield 1
    except ValueError:
        names = []
        f = sys._getframe()
        while f is not None:
            names.append(f.f_code.co_name)
            f = f.f_back
        yield names


def outer():
    yield from inner()


class Base:
    def __init__(self):
        self.res = time.get_clock_info("monotonic").resolution


class Sub(Base):
    def __init__(self, gen):
        self.gen = gen
        super().__init__()


class Case:
    def make(self, gen):
        return Sub(gen)

    def check(self, via):
        g = outer()
        next(g)
        obj = self.make(g)
        local = [1, 2, 3]
        if via == "run":
            names = contextvars.copy_context().run(obj.gen.throw, ValueError)
        else:
            names = functools.reduce(lambda acc, e: obj.gen.throw(e), [ValueError], None)
        try:
            raise KeyError("x")
        except KeyError:
            traceback.clear_frames(sys.exc_info()[2])
        # The running frame kept its locals.
        assert local == [1, 2, 3], local
        assert obj.res > 0
        return names


def drive(n, via):
    c = Case()
    out = None
    for _ in range(n):
        out = c.check(via)
    return out


class ThrowIntoDelegatingTests(unittest.TestCase):
    def test_stack_order_and_clear_frames(self):
        for via in ("run", "reduce"):
            for _ in range(40):
                names = drive(50, via)
                self.assertEqual(names[:2], ["inner", "outer"])
                self.assertIn("check", names)
                self.assertLess(names.index("check"), names.index("drive"))

    def test_clear_frames_refuses_running_frame(self):
        def f():
            x = 42
            try:
                raise KeyError
            except KeyError:
                tb = sys.exc_info()[2]
            traceback.clear_frames(tb)
            return x

        for _ in range(500):
            self.assertEqual(f(), 42)


if __name__ == "__main__":
    unittest.main()
