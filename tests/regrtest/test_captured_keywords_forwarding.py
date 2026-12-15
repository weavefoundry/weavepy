"""f(*args, **kwds) where args and kwds are a closure's captured variables.

contextlib.ExitStack.callback builds such a wrapper (def _exit_wrapper(...):
callback(*args, **kwds)). These tests call wrappers like it from hot loops
and pin the arguments the callee sees, that it gets its own copy of the
keywords, and the errors for keywords that can't be passed.
"""

import collections
import unittest

N = 400


def wrap(callback, /, *args, **kwds):
    def wrapper():
        return callback(*args, **kwds)

    return wrapper


def show(*args, **kwds):
    return args, sorted(kwds.items())


def take_kw(a, b=0, *, c=0):
    return a + b + c


def mutate(**kw):
    kw["added"] = True
    return len(kw)


class Boom(Exception):
    pass


def boom(*args, **kwds):
    raise Boom(args, kwds)


class CapturedKeywordsTests(unittest.TestCase):
    def run_hot(self, f):
        out = None
        for _ in range(N):
            out = f()
        return out

    def test_no_keywords(self):
        self.assertEqual(self.run_hot(wrap(len, "abc")), 3)
        self.assertEqual(self.run_hot(wrap(show, 1, 2)), ((1, 2), []))
        self.assertEqual(self.run_hot(wrap(take_kw, 1, 2)), 3)
        self.assertEqual(self.run_hot(wrap(max, [4, 9, 2])), 9)

    def test_keywords(self):
        self.assertEqual(self.run_hot(wrap(show, 1, x=2)), ((1,), [("x", 2)]))
        self.assertEqual(self.run_hot(wrap(take_kw, 1, c=5)), 6)
        self.assertEqual(self.run_hot(wrap(sorted, [3, 1, 2], reverse=True)), [3, 2, 1])
        self.assertEqual(self.run_hot(wrap(int, "ff", base=16)), 255)

    def test_callee_gets_its_own_copy(self):
        w = wrap(mutate, x=1)
        for _ in range(N):
            self.assertEqual(w(), 2)
        self.assertEqual(w.__closure__[2].cell_contents, {"x": 1})
        empty = wrap(mutate)
        for _ in range(N):
            self.assertEqual(empty(), 1)
        self.assertEqual(empty.__closure__[2].cell_contents, {})

    def test_rebound_keywords(self):
        def make():
            kwds = {}

            def call():
                return show(1, **kwds)

            def set_kw(v):
                nonlocal kwds
                kwds = v

            return call, set_kw

        call, set_kw = make()
        self.assertEqual(self.run_hot(call), ((1,), []))
        set_kw({"k": 2})
        self.assertEqual(self.run_hot(call), ((1,), [("k", 2)]))
        set_kw(collections.UserDict(m=3))
        self.assertEqual(self.run_hot(call), ((1,), [("m", 3)]))
        set_kw(collections.OrderedDict(o=4))
        self.assertEqual(self.run_hot(call), ((1,), [("o", 4)]))
        set_kw({1: 2})
        for _ in range(N):
            with self.assertRaises(TypeError):
                call()
        set_kw([("a", 1)])
        for _ in range(N):
            with self.assertRaises(TypeError):
                call()
        set_kw({})
        self.assertEqual(self.run_hot(call), ((1,), []))

    def test_unbound_cell(self):
        def make():
            def call():
                return show(**kwds)

            out = []
            for _ in range(N):
                try:
                    call()
                except NameError as e:
                    out.append(type(e).__name__)
            kwds = {"z": 1}
            out.append(call())
            return out

        out = make()
        self.assertEqual(out[0], "NameError")
        self.assertEqual(len(out), N + 1)
        self.assertEqual(out[-1], ((), [("z", 1)]))

    def test_duplicate_keyword(self):
        w = wrap(take_kw, 1, a=2)
        for _ in range(N):
            with self.assertRaises(TypeError):
                w()

    def test_raises(self):
        w = wrap(boom, 1, k=2)
        for _ in range(N):
            with self.assertRaises(Boom) as cm:
                w()
        self.assertEqual(cm.exception.args, ((1,), {"k": 2}))
        e = wrap(boom, 1)
        for _ in range(N):
            with self.assertRaises(Boom) as cm:
                e()
        self.assertEqual(cm.exception.args, ((1,), {}))

    def test_args_kinds(self):
        def make(args, kwds):
            def call():
                return show(*args, **kwds)

            return call

        self.assertEqual(self.run_hot(make([1, 2], {})), ((1, 2), []))
        self.assertEqual(self.run_hot(make(iter(()), {})), ((), []))
        self.assertEqual(self.run_hot(make("ab", {"q": 0})), (("a", "b"), [("q", 0)]))

    def test_class_and_bound_method_callees(self):
        class P:
            def __init__(self, a, b=0):
                self.v = a + b

            def m(self, x, y=0):
                return self.v + x + y

        self.assertEqual(self.run_hot(wrap(P, 1, b=2)).v, 3)
        self.assertEqual(self.run_hot(wrap(P(1).m, 2, y=3)), 6)
        self.assertEqual(self.run_hot(wrap(P(1).m, 2)), 3)

    def test_exit_stack_callbacks(self):
        import contextlib

        seen = []

        def add(*xs, mul=1):
            seen.extend(x * mul for x in xs)

        for i in range(N):
            with contextlib.ExitStack() as st:
                st.callback(seen.append, i)
                st.callback(add, i, mul=10)
        self.assertEqual(seen[:4], [0, 0, 10, 1])
        self.assertEqual(len(seen), 2 * N)


if __name__ == "__main__":
    unittest.main()
