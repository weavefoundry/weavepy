"""Closures: functions made anew for each use, and the cells they share.

A closure's cells are held in one tuple, which its calls read in place, and a
function made by a ``def`` or ``lambda`` run before each call runs in its
caller's compiled code. None of it may show.
"""

import gc
import sys
import unittest
import weakref

N = 400


def run(f, *args, times=N):
    """Call `f` often enough for every compiler to have taken it."""
    out = None
    for _ in range(times):
        out = f(*args)
    return out


class Tag:
    pass


class MadePerCall(unittest.TestCase):
    def test_reads_the_cells_of_the_latest(self):
        def outer(n):
            total = 0
            for i in range(n):
                def add(x):
                    return x + i
                total += add(10)
            return total

        for _ in range(60):
            self.assertEqual(outer(100), 1000 + 4950)

    def test_cell_set_after_the_def(self):
        def outer(n):
            out = []
            for i in range(n):
                def get():
                    return late
                late = i * 2
                out.append(get())
            return out

        for _ in range(60):
            self.assertEqual(outer(50), [i * 2 for i in range(50)])

    def test_unset_cell_raises(self):
        def outer(n, unset_at):
            out = []
            for i in range(n):
                def get():
                    return late
                if i != unset_at:
                    late = i
                try:
                    out.append(get())
                except NameError as e:
                    out.append(str(e))
                late = None
                del late
            return out

        want = ("cannot access free variable 'late' where it is not "
                "associated with a value in enclosing scope")
        for _ in range(60):
            self.assertEqual(outer(20, 30), list(range(20)))
        got = outer(20, 7)
        self.assertEqual(got[7], want)
        self.assertEqual(got[:7] + got[8:], [i for i in range(20) if i != 7])

    def test_types_change(self):
        def outer(values):
            out = []
            for v in values:
                f = lambda x: (x, v)
                out.append(f(1))
            return out

        for _ in range(100):
            outer(range(20))
        for values in ([1.5, "a", None, True, 1 << 80], [[], {}, ()]):
            self.assertEqual(outer(values), [(1, v) for v in values])

    def test_defaults(self):
        def outer(n):
            out = 0
            for i in range(n):
                def f(a, b=i, *, c=3):
                    return a + b + c + n
                out += f(1)
            return out

        for _ in range(60):
            self.assertEqual(outer(50), sum(1 + i + 3 + 50 for i in range(50)))

    def test_defaults_replaced(self):
        def outer(n, swap):
            out = []
            for i in range(n):
                def f(a, b=2):
                    return a + b + i
                if i == swap:
                    f.__defaults__ = (100,)
                out.append(f(0))
            return out

        for _ in range(60):
            outer(50, -1)
        got = outer(10, 4)
        self.assertEqual(got[4], 104)
        self.assertEqual(got[3], 5)

    def test_code_replaced(self):
        def outer(n, swap):
            out = []
            for i in range(n):
                def f():
                    return i
                def g():
                    return -i
                if i == swap:
                    f.__code__ = g.__code__
                out.append(f())
            return out

        for _ in range(60):
            outer(50, -1)
        self.assertEqual(outer(6, 3), [0, 1, 2, -3, 4, 5])

    def test_two_shapes_at_one_call(self):
        def outer(n):
            out = 0
            for i in range(n):
                if i & 1:
                    def f(x):
                        return x + i
                else:
                    def f(x):
                        return x * i
                out += f(3)
            return out

        want = sum(3 + i if i & 1 else 3 * i for i in range(50))
        for _ in range(60):
            self.assertEqual(outer(50), want)

    def test_raises_through(self):
        def outer(n, bad):
            for i in range(n):
                def f(x):
                    if x == bad:
                        raise ValueError(i)
                    return x
                f(i)
            return n

        for _ in range(60):
            self.assertEqual(outer(50, -1), 50)
        try:
            outer(50, 9)
        except ValueError as e:
            self.assertEqual(e.args, (9,))
            tb = e.__traceback__
            names = []
            while tb:
                names.append(tb.tb_frame.f_code.co_name)
                last = tb.tb_frame
                tb = tb.tb_next
            self.assertEqual(names[-2:], ["outer", "f"])
            self.assertEqual(last.f_locals, {"x": 9, "bad": 9, "i": 9})
        else:
            self.fail("no exception")

    def test_calls_a_sibling(self):
        def outer(n):
            total = 0
            for i in range(n):
                def g(x):
                    return x + i
                def f(x):
                    return g(x) + g(i)
                total += f(2)
            return total

        want = sum(2 + i + 2 * i for i in range(50))
        for _ in range(60):
            self.assertEqual(outer(50), want)

    def test_released_at_once(self):
        alive = weakref.WeakSet()

        def outer(n):
            most = 0
            for i in range(n):
                t = Tag()
                alive.add(t)
                def f():
                    return t
                f()
                del f, t
                most = max(most, len(alive))
            return most

        for _ in range(60):
            self.assertEqual(outer(20), 0)


class Nonlocal(unittest.TestCase):
    def test_counter(self):
        def counter():
            n = 0
            def step(by=1):
                nonlocal n
                n += by
                return n
            return step

        a, b = counter(), counter()
        for i in range(1, N):
            self.assertEqual(a(), i)
        self.assertEqual(b(5), 5)
        self.assertEqual(a(), N)

    def test_shared_by_two(self):
        def pair():
            v = 0
            def put(x):
                nonlocal v
                v = x
            def get():
                return v
            return put, get

        put, get = pair()
        for i in range(N):
            put(i)
            self.assertEqual(get(), i)
        put([1])
        self.assertEqual(get(), [1])

    def test_delete(self):
        def outer():
            v = 1
            def drop():
                nonlocal v
                del v
            def get():
                return v
            first = get()
            drop()
            try:
                get()
            except NameError:
                return first
            return None

        self.assertEqual(run(outer), 1)

    def test_parameter_in_a_cell(self):
        def outer(a, b, c):
            def f():
                nonlocal b
                b += a
                return b
            f()
            return a, f(), b, c

        self.assertEqual(run(outer, 1, 2, 3), (1, 4, 4, 3))

    def test_recursion(self):
        def outer(n):
            def fact(k):
                return 1 if k < 2 else k * fact(k - 1)
            return fact(n)

        self.assertEqual(run(outer, 10), 3628800)

    def test_activations_have_their_own(self):
        made = []

        def outer(k):
            def f():
                return k
            made.append(f)
            if k:
                outer(k - 1)
            return f()

        for _ in range(50):
            self.assertEqual(outer(8), 8)
        self.assertEqual([f() for f in made], [8, 7, 6, 5, 4, 3, 2, 1, 0] * 50)


class Comprehensions(unittest.TestCase):
    def test_lambdas_share_the_last(self):
        def outer(n):
            return [f() for f in [lambda: i for i in range(n)]]

        self.assertEqual(run(outer, 5), [4] * 5)

    def test_outer_cell_comes_back(self):
        def outer(x):
            def get():
                return x
            fs = [lambda: x for x in range(3)]
            return get(), x, [f() for f in fs]

        self.assertEqual(run(outer, "kept"), ("kept", "kept", [2, 2, 2]))

    def test_outer_cell_comes_back_after_an_error(self):
        def outer(x, bad):
            def get():
                return x
            try:
                [(lambda: x, 1 // (x - bad)) for x in range(3)]
            except ZeroDivisionError:
                pass
            return get(), x

        self.assertEqual(run(outer, "kept", 9), ("kept", "kept"))
        self.assertEqual(outer("kept", 1), ("kept", "kept"))

    def test_nested(self):
        def outer(n):
            return [[(lambda: (i, j))() for j in range(i)] for i in range(n)]

        self.assertEqual(run(outer, 3), [[], [(1, 0)], [(2, 0), (2, 1)]])


class Generators(unittest.TestCase):
    def test_shares_its_makers_cell(self):
        def outer(n):
            v = 0
            def gen():
                nonlocal v
                for _ in range(n):
                    v += 1
                    yield v
            out = []
            for x in gen():
                v += 10
                out.append(x)
            return out, v

        self.assertEqual(run(outer, 3), ([1, 12, 23], 33))

    def test_own_cell_outlives_it(self):
        def gen(n):
            for i in range(n):
                yield lambda: i

        def outer(n):
            fs = list(gen(n))
            return [f() for f in fs]

        self.assertEqual(run(outer, 4), [3, 3, 3, 3])

    def test_closed_while_shared(self):
        def gen():
            held = Tag()
            yield lambda: held
            yield None

        g = gen()
        f = next(g)
        ref = weakref.ref(f())
        g.close()
        self.assertIs(f(), ref())
        del f
        gc.collect()
        self.assertIsNone(ref())

    def test_generator_expression(self):
        def outer(xs, k):
            return sum(x * k for x in xs), list((lambda: x + k)() for x in xs)

        self.assertEqual(run(outer, [1, 2, 3], 2), (12, [3, 4, 5]))

    def test_coroutine(self):
        async def leaf(get):
            return get() + 1

        async def main(n):
            total = 0
            for i in range(n):
                total += await leaf(lambda: i)
            return total

        for _ in range(60):
            c = main(20)
            with self.assertRaises(StopIteration) as cm:
                c.send(None)
            self.assertEqual(cm.exception.value, 210)


class Collected(unittest.TestCase):
    def setUp(self):
        gc.collect()

    def test_function_in_its_own_cell(self):
        def outer():
            t = Tag()
            def f(k):
                return f(k - 1) if k else t
            f(2)
            return weakref.ref(t)

        refs = [outer() for _ in range(N)]
        gc.collect()
        self.assertEqual([r for r in refs if r() is not None], [])

    def test_suspended_generator(self):
        def outer():
            t = Tag()
            def gen():
                yield t
                yield g
            g = gen()
            next(g)
            t.g = g
            return weakref.ref(t)

        refs = [outer() for _ in range(N)]
        gc.collect()
        self.assertEqual([r for r in refs if r() is not None], [])

    def test_live_ones_stay(self):
        def outer(i):
            t = Tag()
            t.i = i
            def gen():
                yield t.i
                yield t.i + 1
            g = gen()
            t.g = g
            return g

        gens = [outer(i) for i in range(50)]
        firsts = [next(g) for g in gens]
        for _ in range(3):
            gc.collect()
        self.assertEqual(firsts, list(range(50)))
        self.assertEqual([next(g) for g in gens], list(range(1, 51)))

    def test_cell_and_closure_seen_by_gc(self):
        def outer():
            t = Tag()
            def f():
                return t
            return f, t

        f, t = outer()
        cell = f.__closure__[0]
        self.assertTrue(any(r is t for r in gc.get_referents(cell)))
        self.assertTrue(any(r is cell or r is f.__closure__
                            for r in gc.get_referents(f)))


class Introspection(unittest.TestCase):
    def test_closure_is_one_tuple(self):
        def outer(a, b):
            def f():
                return a, b
            return f

        f = run(outer, 1, 2)
        self.assertIs(type(f.__closure__), tuple)
        self.assertIs(f.__closure__, f.__closure__)
        self.assertEqual([c.cell_contents for c in f.__closure__], [1, 2])
        f.__closure__[0].cell_contents = 9
        self.assertEqual(f(), (9, 2))
        self.assertIsNone(run.__closure__)

    def test_function_type_with_a_closure(self):
        def outer(a):
            def f(x):
                return a + x
            return f

        F = type(outer)
        f = outer(1)
        cells = (type(f.__closure__[0])(50),)
        g = F(f.__code__, globals(), "g", None, cells)
        self.assertIs(g.__closure__, cells)
        for i in range(N):
            self.assertEqual(g(i), 50 + i)
            self.assertEqual(f(i), 1 + i)

    def test_function_type_checks_the_closure(self):
        def outer(a):
            def f():
                return a
            return f

        F = type(outer)
        code = outer(1).__code__
        cell = outer(1).__closure__[0]
        for closure, error, text in [
            (None, TypeError, "arg 5 (closure) must be tuple"),
            ([cell], TypeError, "arg 5 (closure) must be None or tuple"),
            ((), ValueError, "f requires closure of length 1, not 0"),
            ((cell, cell), ValueError, "f requires closure of length 1, not 2"),
            ((3,), TypeError, "arg 5 (closure) expected cell, found int"),
        ]:
            with self.assertRaises(error) as cm:
                F(code, globals(), None, None, closure)
            self.assertEqual(str(cm.exception), text)

    def test_exec_with_a_closure(self):
        v = 1

        def body():
            nonlocal v
            v += 1

        cells = body.__closure__
        for _ in range(100):
            exec(body.__code__, globals(), closure=cells)
        self.assertEqual(v, 101)

    def test_frame_locals(self):
        def outer(a):
            b = a + 1
            def f():
                return b
            seen = dict(sys._getframe().f_locals)
            seen.pop("f")
            return seen, f()

        self.assertEqual(run(outer, 1), ({"a": 1, "b": 2}, 2))

    def test_frame_clear(self):
        def outer(fail):
            t = Tag()
            def f():
                return t
            if fail:
                raise ValueError(f)
            return f

        for _ in range(N):
            outer(False)
        try:
            outer(True)
        except ValueError as e:
            f = e.args[0]
            ref = weakref.ref(f())
            e.__traceback__.tb_next.tb_frame.clear()
            self.assertIs(f(), ref())

    def test_class_cell(self):
        class Base:
            def go(self):
                return 1

        def make():
            class Sub(Base):
                def go(self):
                    return super().go() + 1

                def cls(self):
                    return __class__
            return Sub

        for _ in range(100):
            C = make()
            c = C()
            self.assertEqual(c.go(), 2)
            self.assertIs(c.cls(), C)


if __name__ == "__main__":
    unittest.main()
