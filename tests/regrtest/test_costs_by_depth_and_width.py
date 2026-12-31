"""Things whose cost must not grow with what surrounds them: locals() deep in
a recursion, keyword-only defaults of functions with many, comparisons of
nested containers, attributes of classes with many subclasses, and classes
raised without a call. Their results, against ones worked out by hand."""

import gc
import sys
import time
import unittest


class TestLocals(unittest.TestCase):

    def test_deep_in_a_recursion(self):
        def down(n, extra):
            here = n * 2
            if n == 0:
                return locals()
            inner = down(n - 1, extra)
            return inner

        for depth in (0, 1, 5, 400):
            self.assertEqual(down(depth, "x"), {
                "n": 0, "extra": "x", "here": 0, "down": down})

    def test_cells_and_free_variables(self):
        def outer(a):
            b = a + 1

            def inner(c):
                d = b + c
                out = locals()
                return out, d
            before = locals()
            got = inner(3)
            b = 50
            return before, got, inner(1)

        for _ in range(200):
            before, (got, d), (later, _) = outer(1)
            self.assertEqual(got, {"c": 3, "d": 5, "b": 2})
            self.assertEqual(d, 5)
            self.assertEqual(later["b"], 50)
            self.assertEqual(before["b"], 2)
            self.assertEqual(sorted(before), ["a", "b", "inner"])

    def test_names_without_values(self):
        def f(flag):
            if flag:
                x = 1
            y = 2
            del y
            return locals()

        for _ in range(200):
            self.assertEqual(f(False), {"flag": False})
            self.assertEqual(f(True), {"flag": True, "x": 1})

    def test_each_call_has_a_dict_of_its_own(self):
        def f():
            a = 1
            one = locals()
            one["a"] = 5
            one["new"] = 6
            two = locals()
            return a, one, two

        for _ in range(200):
            a, one, two = f()
            self.assertEqual(a, 1)
            self.assertEqual(one, {"a": 5, "new": 6})
            self.assertEqual(two["a"], 1)
            self.assertNotIn("new", two)

    def test_after_a_write_through_the_frame(self):
        def f():
            a = 1
            fl = sys._getframe().f_locals
            fl["a"] = 7
            fl["other"] = 8
            return a, dict(locals())

        for _ in range(200):
            a, got = f()
            self.assertEqual(a, 7)
            self.assertEqual(got["a"], 7)
            self.assertEqual(got["other"], 8)

    def test_vars_and_dir(self):
        def f(q):
            z = 1
            return vars(), dir()

        for _ in range(200):
            self.assertEqual(f(3), ({"q": 3, "z": 1}, ["q", "z"]))

        def g(q):
            v = vars()
            z = 1
            d = dir()
            return v, d, vars

        def h(n):
            here = n
            got = [vars(), dir()]
            if n:
                got += h(n - 1)
            return got

        for _ in range(200):
            self.assertEqual(g(3)[:2], ({"q": 3}, ["q", "v", "z"]))
            free = {"h": h}
            self.assertEqual(h(1), [
                {"n": 1, "here": 1, **free}, ["h", "here", "n"],
                {"n": 0, "here": 0, **free}, ["h", "here", "n"]])

    def test_in_comprehensions_generators_and_classes(self):
        def f(n):
            return [sorted(locals()) for i in range(n)]

        def g(n):
            k = n
            yield sorted(locals())
            m = k
            yield sorted(locals()), m

        for _ in range(100):
            self.assertEqual(f(2), [["i", "n"]] * 2)
            self.assertEqual(list(g(4)), [["k", "n"], (["k", "m", "n"], 4)])

            class C:
                a = 1
                b = sorted(k for k in locals() if not k.startswith("__"))
            self.assertEqual(C.b, ["a"])

    def test_in_a_module_and_exec(self):
        ns = {}
        exec("a = 1\nb = locals() is globals()\nc = 'a' in dir()", ns)
        self.assertTrue(ns["b"])
        self.assertTrue(ns["c"])
        mine = {}
        exec("x = 5\ny = locals()", {}, mine)
        self.assertIs(mine["y"], mine)


class TestKeywordOnlyDefaults(unittest.TestCase):

    def make(self, n, without=()):
        names = ["k%d" % i for i in range(n)]
        params = ", ".join(
            k if i in without else "%s=%d" % (k, i)
            for i, k in enumerate(names))
        ns = {}
        exec("def f(a, *, %s):\n    return a, (%s,)" %
             (params, ", ".join(names)), ns)
        return ns["f"]

    def test_all_defaults(self):
        for n in (1, 2, 7, 40, 200):
            f = self.make(n)
            for _ in range(60):
                self.assertEqual(f(9), (9, tuple(range(n))))

    def test_some_passed(self):
        f = self.make(12)
        for _ in range(300):
            self.assertEqual(f(1, k5=-5), (1, (0, 1, 2, 3, 4, -5) +
                                           tuple(range(6, 12))))
            self.assertEqual(f(1, k11=-1, k0=-2)[1],
                             (-2,) + tuple(range(1, 11)) + (-1,))

    def test_some_without_defaults(self):
        f = self.make(6, without=(0, 3))
        for _ in range(300):
            self.assertEqual(f(1, k3="c", k0="a")[1], ("a", 1, 2, "c", 4, 5))
            with self.assertRaises(TypeError) as e:
                f(1, k0=1)
            self.assertIn("'k3'", str(e.exception))
            self.assertIn("missing 1 required keyword-only argument",
                          str(e.exception))

    def test_defaults_replaced(self):
        f = self.make(4)
        want = (0, 1, 2, 3)
        for i in range(300):
            if i == 100:
                f.__kwdefaults__ = {"k3": "d", "k1": "b", "k0": "a",
                                    "k2": "c", "unknown": 1}
                want = ("a", "b", "c", "d")
            if i == 200:
                f.__kwdefaults__ = {"k2": "z", "k1": "y"}
            if i < 200:
                self.assertEqual(f(0)[1], want)
            else:
                self.assertEqual(f(0, k0=1, k3=2)[1], (1, "y", "z", 2))
                with self.assertRaises(TypeError):
                    f(0, k0=1)


def nest(depth, leaf, kind):
    x = leaf
    for _ in range(depth):
        x = {"k": x} if kind is dict else kind([x])
    return x


class TestNestedComparisons(unittest.TestCase):

    def test_equal_and_not(self):
        for kind in (list, tuple, dict):
            for depth in (1, 7, 8, 9, 30, 63, 64, 65, 200):
                a, b, c = (nest(depth, v, kind) for v in (1, 1.0, 2))
                self.assertTrue(a == b)
                self.assertFalse(a != b)
                self.assertFalse(a == c)
                self.assertTrue(a != c)
                if kind is not dict:
                    self.assertTrue(a < c)
                    self.assertTrue(c >= b)
                    self.assertFalse(c < a)

    def test_items_with_a_comparison_of_their_own(self):
        log = []

        class E:
            def __init__(self, v):
                self.v = v

            def __eq__(self, other):
                log.append(self.v)
                return self.v == other.v

            __hash__ = None

        for depth in (3, 12, 70):
            for kind in (list, tuple, dict):
                del log[:]
                self.assertTrue(nest(depth, E(1), kind) ==
                                nest(depth, E(1), kind))
                self.assertFalse(nest(depth, E(1), kind) ==
                                 nest(depth, E(2), kind))
                self.assertEqual(log, [1, 1])

    def test_containers_in_themselves(self):
        a, b = [], []
        a.append(a)
        b.append(b)
        with self.assertRaises(RecursionError):
            a == b
        self.assertTrue(a == a)

    def test_too_deep(self):
        a, b = nest(100000, 1, list), nest(100000, 1, list)
        with self.assertRaises(RecursionError):
            a == b


class TestManySubclasses(unittest.TestCase):

    def test_changes_reach_all_of_them(self):
        class Base:
            pass

        class Left(Base):
            pass

        class Right(Base):
            pass

        both = [type("B%d" % i, (Left, Right), {}) for i in range(50)]
        lone = [type("L%d" % i, (Base,), {}) for i in range(50)]
        deep = [Base]
        for i in range(50):
            deep.append(type("D%d" % i, (deep[-1],), {}))
        every = [c() for c in both + lone + deep]

        def read(x):
            return x.what

        for n in range(120):
            Base.what = n
            self.assertEqual({read(x) for x in every}, {n})
        Right.what = "r"
        self.assertEqual({read(x) for x in every[:50]}, {"r"})
        self.assertEqual({read(x) for x in every[50:]}, {n})
        Left.what = "l"
        self.assertEqual({read(x) for x in every[:50]}, {"l"})
        del Left.what, Right.what, Base.what
        for x in every:
            with self.assertRaises(AttributeError):
                read(x)
        Base.__getattribute__ = lambda self, name: "all"
        self.assertEqual({read(x) for x in every}, {"all"})
        del Base.__getattribute__
        with self.assertRaises(AttributeError):
            read(every[0])

    def test_finalizers_given_later(self):
        class Base:
            pass

        kinds = [type("K%d" % i, (Base,), {}) for i in range(40)]
        log = []
        Base.__del__ = lambda self: log.append(type(self).__name__)
        for k in kinds:
            k()
        gc.collect()
        self.assertEqual(log, ["K%d" % i for i in range(40)])

    def test_the_cost_of_a_new_attribute(self):
        def cost(n):
            class Base:
                pass
            kinds = [type("K", (Base,), {}) for _ in range(n)]
            best = 1e9
            for i in range(5):
                t = time.perf_counter()
                for j in range(4):
                    setattr(Base, "a%d_%d" % (i, j), 1)
                best = min(best, time.perf_counter() - t)
            del kinds
            return best
        # Ten times the subclasses: not a hundred times the time.
        self.assertLess(cost(2000), cost(200) * 45 + 0.002)


class TestClassesRaisedBare(unittest.TestCase):

    def catch(self, cls, n=300):
        """What `raise cls` in a loop leaves in the handler."""
        seen = []
        for _ in range(n):
            try:
                raise cls
            except BaseException as e:
                seen.append(e)
        return seen

    def test_plain(self):
        class E(Exception):
            pass

        class F(E, KeyError):
            detail = 5

        for cls in E, F:
            seen = self.catch(cls)
            self.assertEqual(len({id(e) for e in seen}), len(seen))
            for e in seen:
                self.assertIs(type(e), cls)
                self.assertEqual(e.args, ())
                self.assertIsNone(e.__cause__)
                self.assertIsNone(e.__context__)
                self.assertEqual(e.__traceback__.tb_frame.f_code.co_name,
                                 "catch")
                self.assertIsNone(e.__traceback__.tb_next)
        self.assertEqual(seen[0].detail, 5)
        seen[0].own = 1
        self.assertFalse(hasattr(seen[1], "own"))

    def test_with_a_constructor(self):
        class Init(Exception):
            def __init__(self):
                self.n = 7

        class New(Exception):
            def __new__(cls):
                x = super().__new__(cls)
                x.made = cls.__name__
                return x

        class Needs(Exception):
            def __init__(self, x):
                pass

        self.assertEqual({e.n for e in self.catch(Init)}, {7})
        self.assertEqual({e.made for e in self.catch(New)}, {"New"})
        self.assertEqual({type(e) for e in self.catch(Needs)}, {TypeError})

    def test_a_constructor_given_later(self):
        class E(Exception):
            pass

        def init(self):
            self.late = True

        self.catch(E)
        E.__init__ = init
        self.assertTrue(all(e.late for e in self.catch(E)))
        del E.__init__
        self.assertFalse(any(hasattr(e, "late") for e in self.catch(E)))

    def test_a_metaclass_call(self):
        calls = []

        class Meta(type):
            def __call__(cls, *args):
                calls.append(cls)
                return super().__call__(*args)

        class E(Exception, metaclass=Meta):
            pass

        self.catch(E, 100)
        self.assertEqual(calls, [E] * 100)

    def test_a_finalizer(self):
        log = []

        class E(Exception):
            def __del__(self):
                log.append(1)

        def run():
            for _ in range(200):
                try:
                    raise E
                except E:
                    pass
        run()
        gc.collect()
        self.assertEqual(len(log), 200)

    def test_context_and_cause(self):
        class E(Exception):
            pass

        class G(Exception):
            pass

        for _ in range(300):
            try:
                try:
                    raise E
                except E as e:
                    first = e
                    raise G
            except G as g:
                self.assertIs(g.__context__, first)
                self.assertFalse(g.__suppress_context__)
            try:
                raise G from E
            except G as g:
                self.assertIs(type(g.__cause__), E)
                self.assertTrue(g.__suppress_context__)

    def test_not_an_exception(self):
        class N:
            pass

        for _ in range(200):
            with self.assertRaisesRegex(
                    TypeError, "exceptions must derive from BaseException"):
                raise N

    def test_across_calls_and_generators(self):
        class E(Exception):
            pass

        def f(n):
            if n == 0:
                raise E
            return f(n - 1)

        def g():
            try:
                yield 1
                raise E
            finally:
                done.append(1)

        done = []
        for _ in range(200):
            try:
                f(3)
            except E as e:
                tb = e.__traceback__
            depth = 0
            while tb:
                depth += 1
                tb = tb.tb_next
            self.assertEqual(depth, 5)
            with self.assertRaises(E):
                list(g())
        self.assertEqual(len(done), 200)


if __name__ == "__main__":
    unittest.main()
