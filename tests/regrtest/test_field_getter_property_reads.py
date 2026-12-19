"""Properties whose getter returns one of `self`'s fields
(`return self._x`), read at sites warm enough to take them in place,
interpreted and compiled."""

import sys
import unittest

N = 3000


class P:
    def __init__(self, x):
        self._x = x

    @property
    def x(self):
        return self._x


class S:
    __slots__ = ("_x",)

    def __init__(self, x):
        self._x = x

    @property
    def x(self):
        return self._x


class Q(P):
    @property
    def x(self):
        return self._x * 2


class FieldGetterReads(unittest.TestCase):
    def test_values_follow_the_field(self):
        p = P(0)
        total = 0
        for i in range(N):
            p._x = i
            total += p.x
        self.assertEqual(total, sum(range(N)))

    def test_slots(self):
        s = S(5)
        self.assertEqual(sum(s.x for _ in range(N)), 5 * N)

    def test_missing_field_raises_from_getter(self):
        p = P(1)
        for _ in range(N):
            p.x
        del p._x
        try:
            p.x
        except AttributeError as e:
            exc = e
        else:
            self.fail("no AttributeError")
        self.assertIn("_x", str(exc))
        tb = exc.__traceback__
        names = []
        while tb is not None:
            names.append(tb.tb_frame.f_code.co_name)
            tb = tb.tb_next
        self.assertIn("x", names)

    def test_mixed_classes(self):
        objs = [P(1), Q(1), S(1)] * 1000
        self.assertEqual(sum(o.x for o in objs), 4000)

    def test_class_changes(self):
        class R:
            def __init__(self):
                self._x = 3

            @property
            def x(self):
                return self._x

        r = R()
        for _ in range(N):
            self.assertEqual(r.x, 3)
        R.x = property(lambda self: -1)
        self.assertEqual(r.x, -1)
        R.x = 7
        self.assertEqual(r.x, 7)

    def test_instance_dict_does_not_shadow(self):
        p = P(4)
        p.__dict__["x"] = "shadow"
        for _ in range(N):
            self.assertEqual(p.x, 4)

    def test_tracing_sees_the_getter(self):
        p = P(2)
        for _ in range(N):
            p.x
        calls = []

        def tracer(frame, event, arg):
            if event == "call":
                calls.append(frame.f_code.co_name)
            return None

        def read():
            return p.x

        for _ in range(N):
            read()
        sys.settrace(tracer)
        try:
            read()
        finally:
            sys.settrace(None)
        self.assertEqual(calls, ["read", "x"])

    def test_profiling_sees_the_getter(self):
        p = P(2)

        def read():
            return p.x

        for _ in range(N):
            read()
        calls = []

        def prof(frame, event, arg):
            if event == "call":
                calls.append(frame.f_code.co_name)

        sys.setprofile(prof)
        try:
            read()
        finally:
            sys.setprofile(None)
        self.assertIn("x", calls)

    def test_recursion_limit(self):
        p = P(1)
        for _ in range(N):
            p.x

        def deep(n):
            if n == 0:
                return p.x
            return deep(n - 1)

        old = sys.getrecursionlimit()
        sys.setrecursionlimit(200)
        try:
            outcomes = set()
            for depth in range(150, 260):
                try:
                    deep(depth)
                    outcomes.add("ok")
                except RecursionError:
                    outcomes.add("deep")
            self.assertEqual(outcomes, {"ok", "deep"})
        finally:
            sys.setrecursionlimit(old)


if __name__ == "__main__":
    unittest.main()
