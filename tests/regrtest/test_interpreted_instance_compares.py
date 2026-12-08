"""Comparisons whose left operand is a plain instance with a Python
comparison method, against a builtin value or another instance, in
loops long enough for the frameless lanes (interpreted and compiled)."""

import sys
import unittest

N = 3000


class V:
    def __init__(self, v):
        self.v = v

    def __eq__(self, o):
        return self.v == o

    def __lt__(self, o):
        return self.v < o.v

    __hash__ = None


class Odd:
    def __eq__(self, o):
        return NotImplemented


class Counted:
    calls = 0

    def __eq__(self, o):
        Counted.calls += 1
        return True


class Weird:
    def __eq__(self, o):
        return (1, o)


class Base:
    def __eq__(self, o):
        return "base"


class Sub(Base):
    def __eq__(self, o):
        return "sub"


class Raises:
    def __eq__(self, o):
        raise KeyError(o)


class Plain:
    pass


class InstanceCompares(unittest.TestCase):
    def test_against_scalars(self):
        v = V(3)
        hits = 0
        for i in range(N):
            hits += (v == i % 5) + (v == 3.0) + (v == "3") + (v == None)
            hits += (v != 3)
        self.assertEqual(hits, N // 5 + (N % 5 > 3) + N)

    def test_ordering(self):
        a, b = V(1), V(2)
        n = 0
        for _ in range(N):
            n += (a < b) + (b < a) + (b > a)
        self.assertEqual(n, 2 * N)

    def test_not_implemented(self):
        o = Odd()
        for _ in range(N):
            self.assertFalse(o == 3)
            self.assertTrue(o != 3)
            self.assertTrue(o == o)

    def test_side_effects_run_each_time(self):
        c = Counted()
        Counted.calls = 0
        for _ in range(N):
            c == 1
        self.assertEqual(Counted.calls, N)

    def test_non_bool_results(self):
        w = Weird()
        for i in range(N):
            self.assertEqual(w == i, (1, i))
        for _ in range(N):
            if w == 0:
                pass
            else:
                self.fail("a non-empty tuple is true")

    def test_subclass_reflected_first(self):
        b, s = Base(), Sub()
        for _ in range(N):
            self.assertEqual(b == s, "sub")
            self.assertEqual(s == b, "sub")
            self.assertEqual(b == b, "base")

    def test_raises(self):
        r = Raises()
        for i in range(50):
            with self.assertRaises(KeyError) as cm:
                r == i
            self.assertEqual(cm.exception.args, (i,))

    def test_identity_for_plain(self):
        p, q = Plain(), Plain()
        n = 0
        for _ in range(N):
            n += (p == p) + (p == q) + (p == 1) + (p != q)
        self.assertEqual(n, 2 * N)

    def test_class_changes(self):
        class C:
            def __eq__(self, o):
                return o == 1

        c = C()
        for _ in range(N):
            self.assertTrue(c == 1)
        C.__eq__ = lambda self, o: o == 2
        self.assertFalse(c == 1)
        self.assertTrue(c == 2)
        del C.__eq__
        self.assertFalse(c == 2)
        self.assertTrue(c == c)

    def test_temporaries_released(self):
        import gc

        class D:
            died = 0

            def __init__(self, v):
                self.v = v

            def __eq__(self, o):
                return self.v == o

            def __del__(self):
                D.died += 1

        for i in range(N):
            self.assertTrue(D(i) == i)
        gc.collect()
        self.assertEqual(D.died, N)

    def test_tracing_sees_the_method(self):
        v = V(1)

        def cmp():
            return v == 1

        for _ in range(N):
            cmp()
        calls = []

        def tracer(frame, event, arg):
            if event == "call":
                calls.append(frame.f_code.co_name)
            return None

        sys.settrace(tracer)
        try:
            r = cmp()
        finally:
            sys.settrace(None)
        self.assertTrue(r)
        self.assertEqual(calls, ["cmp", "__eq__"])


if __name__ == "__main__":
    unittest.main()
