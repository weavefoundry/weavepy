"""Keyword calls of functions made anew for each caller, from sites that
see one code object through many function objects."""
import types
import unittest

LOOPS = 600


class Fresh(unittest.TestCase):
    def test_local_function(self):
        for i in range(LOOPS):
            def f(a, b, c=3):
                return (a, b, c)
            self.assertEqual(f(a=i, b=2), (i, 2, 3))
            self.assertEqual(f(b=i, a=2), (2, i, 3))
            self.assertEqual(f(1, c=i, b=2), (1, 2, i))

    def test_closure(self):
        def make(k):
            def f(x, *, y=0):
                return x * k + y
            return f
        for i in range(LOOPS):
            f = make(i)
            self.assertEqual(f(x=2, y=1), 2 * i + 1)
            self.assertEqual(f(2, y=1), 2 * i + 1)
            self.assertEqual(f(x=2), 2 * i)

    def test_defaults_per_function(self):
        for i in range(LOOPS):
            def f(a, b=i, *, c=i + 1):
                return (a, b, c)
            self.assertEqual(f(a=0), (0, i, i + 1))
            self.assertEqual(f(0, c=5), (0, i, 5))
            self.assertEqual(f(b=7, a=0), (0, 7, i + 1))

    def test_star_parameters(self):
        for i in range(LOOPS):
            def f(a, *args, k=1, **kw):
                return (a, args, k, kw)
            self.assertEqual(f(1, 2, 3, k=i), (1, (2, 3), i, {}))
            self.assertEqual(f(a=1, z=i), (1, (), 1, {"z": i}))
            self.assertEqual(f(1, 2, z=i, k=4), (1, (2,), 4, {"z": i}))
            got = f(1, z=1, y=2, x=3)[3]
            self.assertEqual(list(got), ["z", "y", "x"])

    def test_positional_only(self):
        for i in range(LOOPS):
            def f(a, /, b, **kw):
                return (a, b, kw)
            self.assertEqual(f(1, b=i), (1, i, {}))
            self.assertEqual(f(1, b=i, a=9), (1, i, {"a": 9}))
            with self.assertRaises(TypeError):
                f(a=1, b=2) if i % 50 == 0 else f()

    def test_generators_and_coroutines(self):
        def drive(c):
            try:
                c.send(None)
            except StopIteration as e:
                return e.value
            raise AssertionError
        for i in range(LOOPS):
            def g(n, step=1):
                yield from range(0, n, step)

            async def c(n, *, m):
                return n + m
            self.assertEqual(list(g(n=4, step=2)), [0, 2])
            self.assertEqual(list(g(3)), [0, 1, 2])
            self.assertEqual(drive(c(i, m=1)), i + 1)
            self.assertEqual(drive(c(m=1, n=i)), i + 1)

    def test_lambdas(self):
        for i in range(LOOPS):
            f = lambda x, y=i: x - y
            self.assertEqual(f(x=i), 0)
            self.assertEqual(f(y=1, x=3), 2)


class Changed(unittest.TestCase):
    def test_same_code_without_defaults(self):
        def f(a, b=2):
            return (a, b)
        bare = types.FunctionType(f.__code__, globals())

        def call(g):
            return g(a=1)
        for i in range(LOOPS):
            self.assertEqual(call(f), (1, 2))
        for i in range(50):
            with self.assertRaisesRegex(
                    TypeError, "missing 1 required positional argument: 'b'"):
                call(bare)
            self.assertEqual(call(f), (1, 2))

    def test_same_code_without_kwdefaults(self):
        def f(*, a, b=2):
            return (a, b)
        bare = types.FunctionType(f.__code__, globals())

        def call(g):
            return g(a=1)
        for i in range(LOOPS):
            self.assertEqual(call(f), (1, 2))
        for i in range(50):
            with self.assertRaisesRegex(TypeError, "keyword-only argument"):
                call(bare)

    def test_defaults_changed(self):
        def f(a, b=2, *, c=3):
            return (a, b, c)

        def call(g):
            return g(a=1)
        for i in range(LOOPS):
            self.assertEqual(call(f), (1, 2, 3))
        f.__defaults__ = (20,)
        self.assertEqual(call(f), (1, 20, 3))
        f.__kwdefaults__ = {"c": 30}
        self.assertEqual(call(f), (1, 20, 30))
        f.__defaults__ = None
        with self.assertRaises(TypeError):
            call(f)
        f.__defaults__ = (2,)
        f.__kwdefaults__ = None
        with self.assertRaises(TypeError):
            call(f)

    def test_code_changed(self):
        def f(a, b):
            return (a, b)

        def h(b, a):
            return (b, a)

        def call(g):
            return g(a=1, b=2)
        for i in range(LOOPS):
            self.assertEqual(call(f), (1, 2))
        f.__code__ = h.__code__
        for i in range(LOOPS):
            self.assertEqual(call(f), (2, 1))

    def test_functions_in_turn(self):
        def one(a, b, c=0):
            return ("one", a, b, c)

        def two(b, a, c=0):
            return ("two", a, b, c)

        def three(c=0, **kw):
            return ("three", kw["a"], kw["b"], c)

        def four(*, c=0, b, a):
            return ("four", a, b, c)

        def call(g, x):
            return g(b=x, a=1)
        fs = (one, two, three, four)
        for i in range(LOOPS):
            g = fs[i % 4]
            self.assertEqual(call(g, i), (g.__name__, 1, i, 0))

    def test_errors(self):
        def outer(i):
            def f(a, b=2):
                return a + b
            if i % 3 == 0:
                return f(a=i, z=1)
            if i % 3 == 1:
                return f(b=i)
            return f(i, a=i)
        texts = ("got an unexpected keyword argument 'z'",
                 "missing 1 required positional argument: 'a'",
                 "got multiple values for argument 'a'")
        for i in range(LOOPS):
            with self.assertRaises(TypeError) as cm:
                outer(i)
            self.assertIn(texts[i % 3], str(cm.exception))

    def test_methods(self):
        for i in range(LOOPS // 4):
            class C:
                def m(self, a, *, b=i):
                    return (a, b)

                @staticmethod
                def s(a, b):
                    return (a, b)

                @classmethod
                def c(cls, a, b=i):
                    return (a, b)
            o = C()
            for _ in range(3):
                self.assertEqual(o.m(a=1), (1, i))
                self.assertEqual(o.s(b=1, a=2), (2, 1))
                self.assertEqual(C.c(a=1), (1, i))
                self.assertEqual(o.c(b=3, a=1), (1, 3))


if __name__ == "__main__":
    unittest.main()
