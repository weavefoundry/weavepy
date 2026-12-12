"""Callbacks called through functools.partial and star calls, classes that
count in their methods and context hooks, and class names read off type(x).

Each loop runs long enough for the compiled tiers to take it, and each
check changes something a remembered fact could have gone stale on.
"""

import functools
import unittest

N = 3000


class Counter:
    def __init__(self):
        self.n = 0
        self.total = 0
        self.last = None
        self.tag = None

    def seen(self, x, scale=1):
        self.n += 1
        self.total += x * scale

    def pair(self, x, y=10, scale=1):
        self.n += 1
        self.total += (x + y) * scale

    def kwonly(self, x, *, scale=1):
        self.n += 1
        self.total += x * scale

    def keep(self, x, tag="t"):
        self.last = x
        self.tag = tag


def plain(x, scale=1):
    return x * scale


class Bus:
    def __init__(self):
        self.subs = {}

    def on(self, ev, fn):
        self.subs.setdefault(ev, []).append(fn)

    def emit(self, ev, *args, **kw):
        for fn in self.subs.get(ev, ()):
            fn(*args, **kw)


class PartialCalls(unittest.TestCase):
    def test_keyword_partial_of_bound_method(self):
        c = Counter()
        p = functools.partial(c.seen, scale=2)
        for i in range(N):
            p(i)
        self.assertEqual((c.n, c.total), (N, 2 * sum(range(N))))

    def test_positional_partial_of_bound_method(self):
        c = Counter()
        p = functools.partial(c.seen, 5)
        q = functools.partial(c.seen, 5, scale=3)
        for i in range(N):
            p()
            q()
            p(scale=2)
        self.assertEqual((c.n, c.total), (3 * N, N * (5 + 15 + 10)))

    def test_call_keywords_override(self):
        c = Counter()
        p = functools.partial(c.seen, scale=2)
        for i in range(N):
            p(1, scale=5)
            p(1)
        self.assertEqual(c.total, 7 * N)

    def test_errors_keep_raising(self):
        c = Counter()
        p = functools.partial(c.seen, scale=2)
        bad = functools.partial(c.seen, nope=1)
        errors = 0
        for i in range(N):
            p(i)
            try:
                bad(i)
            except TypeError:
                errors += 1
            try:
                p(1, 2, 3)
            except TypeError:
                errors += 1
            try:
                p()
            except TypeError:
                errors += 1
        self.assertEqual(errors, 3 * N)
        self.assertEqual(c.n, N)

    def test_keywords_changed_between_calls(self):
        c = Counter()
        p = functools.partial(c.seen, scale=2)
        for i in range(N):
            p(1)
        p.keywords["scale"] = 7
        for i in range(N):
            p(1)
        del p.keywords["scale"]
        for i in range(N):
            p(1)
        self.assertEqual(c.total, N * (2 + 7 + 1))

    def test_other_callables(self):
        c = Counter()
        fs = [
            functools.partial(plain, scale=3),
            functools.partial(lambda x, scale=1: x + scale, scale=4),
            functools.partial(int, base=2),
            functools.partial(functools.partial(plain, scale=2)),
            functools.partial(Counter.seen, c, scale=2),
        ]
        out = []
        for i in range(N):
            out = [fs[0](i), fs[1](i), fs[2]("101"), fs[3](i), fs[4](i)]
        self.assertEqual(out, [3 * (N - 1), N - 1 + 4, 5, 2 * (N - 1), None])
        self.assertEqual(c.total, 2 * sum(range(N)))

    def test_partial_subclass_and_temporaries(self):
        class P(functools.partial):
            pass

        c = Counter()
        p = P(c.seen, scale=2)
        for i in range(N):
            p(1)
            functools.partial(c.seen, scale=3)(1)
        self.assertEqual(c.total, 5 * N)

    def test_method_replaced_under_a_partial(self):
        class K:
            def __init__(self):
                self.total = 0

            def seen(self, x, scale=1):
                self.total += x * scale

        k = K()
        p = functools.partial(k.seen, scale=2)
        for i in range(N):
            p(1)
        K.seen = lambda self, x, scale=1: None
        # (The partial holds the method it was made with.)
        for i in range(N):
            p(1)
        self.assertEqual(k.total, 4 * N)
        q = functools.partial(k.seen, scale=2)
        for i in range(N):
            q(1)
        self.assertEqual(k.total, 4 * N)


class StarCalls(unittest.TestCase):
    def test_bound_method_over_tuples(self):
        c = Counter()
        fn = c.pair
        one, two = (1,), (1, 2)
        for i in range(N):
            fn(*one)
            fn(*two)
            fn(*[3, 4])
        self.assertEqual((c.n, c.total), (3 * N, N * (11 + 3 + 7)))

    def test_bound_method_with_keywords(self):
        c = Counter()
        fn = c.pair
        args = (1, 2)
        empty = {}
        kw = {"scale": 3}
        for i in range(N):
            fn(*args, **empty)
            fn(*args, **kw)
            fn(*(1,), **kw)
        self.assertEqual(c.total, N * (3 + 9 + 33))

    def test_argument_errors(self):
        c = Counter()
        fn = c.pair
        errors = 0
        for i in range(N):
            fn(*(1,))
            for args in ((), (1, 2, 3, 4)):
                try:
                    fn(*args)
                except TypeError:
                    errors += 1
            try:
                fn(*(1,), **{"nope": 1})
            except TypeError:
                errors += 1
        self.assertEqual(errors, 3 * N)
        self.assertEqual(c.n, N)

    def test_keyword_only_and_unbound(self):
        c = Counter()
        for i in range(N):
            c.kwonly(*(2,), **{"scale": 3})
            c.kwonly(*(2,))
            Counter.seen(*(c, 3))
            Counter.seen(*(c, 3), **{"scale": 2})
        self.assertEqual(c.total, N * (6 + 2 + 3 + 6))

    def test_heap_arguments_are_kept(self):
        c = Counter()
        fn = c.keep
        for i in range(N):
            fn(*(("item", i),))
            self.assertEqual(c.last, ("item", i))
            fn(*([i, str(i)], "tag" + str(i)))
            self.assertEqual((c.last, c.tag), ([i, str(i)], "tag" + str(i)))

    def test_event_bus(self):
        bus = Bus()
        a, b, c = Counter(), Counter(), Counter()
        log = []
        bus.on("x", a.seen)
        bus.on("x", functools.partial(b.seen, scale=2))
        bus.on("x", lambda x, scale=1: log.append(x) if x == 0 else None)
        bus.on("y", c.seen)
        bus.on("y", functools.partial(c.seen, scale=10))
        for i in range(N):
            bus.emit("x", i)
            bus.emit("y", 1, scale=2)
            bus.emit("none", i)
        s = sum(range(N))
        self.assertEqual((a.total, b.total, log), (s, 2 * s, [0]))
        # (The call's own keyword wins over the partial's.)
        self.assertEqual(c.total, 4 * N)
        with self.assertRaises(TypeError):
            bus.emit("x", 1, 2, 3)


class Span:
    depth = 0
    made = 0

    def __init__(self, log, name):
        Span.made += 1
        self.log = log
        self.name = name

    def __enter__(self):
        Span.depth += 1
        self.log.append(self.name)
        return self

    def __exit__(self, et, ev, tb):
        Span.depth -= 1
        return et is KeyError


class Base:
    made = 0
    LIMIT = 3

    def __init__(self, v):
        type(self).made += 1
        self.v = v

    def capped(self):
        return min(self.v, self.LIMIT)


class Left(Base):
    made = 0


class Right(Base):
    made = 0


class ClassCounters(unittest.TestCase):
    def test_context_hooks_that_count(self):
        Span.depth = Span.made = 0
        t = 0
        for r in range(N):
            log = []
            with Span(log, "a") as a:
                self.assertEqual(Span.depth, 1)
                for i in range(3):
                    with Span(log, "b"), Span(log, "c") as c:
                        try:
                            if i & 1:
                                raise KeyError(i)
                            t += Span.depth
                        finally:
                            t += 1
                self.assertIs(a.log, log)
            self.assertEqual(Span.depth, 0)
            self.assertEqual(log, ["a", "b", "c", "b", "c", "b", "c"])
        self.assertEqual((t, Span.made), (N * 9, N * 7))

    def test_counters_per_subclass(self):
        Base.made = Left.made = Right.made = 0
        t = 0
        for i in range(N):
            t += Left(i).capped() + Right(1).capped() + Base(7).capped()
            if i % 3 == 0:
                t += Left(2).v
        extra = len(range(0, N, 3))
        self.assertEqual((Left.made, Right.made, Base.made), (N + extra, N, N))
        self.assertEqual(t, min(0, 3) + min(1, 3) + min(2, 3) + 3 * (N - 3) + N * 4 + 2 * extra)

    def test_constant_changed_while_a_counter_moves(self):
        class K:
            made = 0
            LIMIT = 3

            def __init__(self, v):
                K.made += 1
                self.v = v

            def capped(self):
                return min(self.v, self.LIMIT)

        t = 0
        for i in range(N):
            t += K(10).capped()
        K.LIMIT = 5
        for i in range(N):
            t += K(10).capped()
        k = K(10)
        k.LIMIT = 7
        for i in range(N):
            t += k.capped()
        self.assertEqual((t, K.made), (N * (3 + 5 + 7), 2 * N + 1))

    def test_init_replaced_after_warm_up(self):
        class K:
            made = 0

            def __init__(self, v):
                K.made += 1
                self.v = v

        for i in range(N):
            k = K(i)
        self.assertEqual((k.v, K.made), (N - 1, N))

        def init2(self, v):
            self.w = v * 2

        K.__init__ = init2
        for i in range(N):
            k = K(i)
        self.assertEqual((k.w, hasattr(k, "v"), K.made), (2 * (N - 1), False, N))

    def test_setter_added_after_warm_up(self):
        class K:
            made = 0

            def __init__(self, v):
                K.made += 1
                self.v = v

        for i in range(N):
            k = K(i)
        seen = []
        K.v = property(lambda self: self._v, lambda self, v: (seen.append(v), setattr(self, "_v", v + 1))[0])
        for i in range(N):
            k = K(i)
        self.assertEqual((k.v, len(seen), K.made), (N, N, 2 * N))

    def test_slots_class_that_counts(self):
        class K:
            __slots__ = ("a", "b")
            made = 0

            def __init__(self, a, b):
                K.made += 1
                self.a = a
                self.b = b

        t = 0
        for i in range(N):
            k = K(i, 1)
            t += k.a + k.b
        self.assertEqual((t, K.made), (sum(range(N)) + N, N))


class Num:
    def __init__(self, v):
        self.v = v


class Neg:
    def __init__(self, e):
        self.e = e


class Add:
    def __init__(self, a, b):
        self.a = a
        self.b = b


class Eval:
    def visit(self, node):
        return getattr(self, "visit_" + type(node).__name__)(node)

    def visit2(self, node):
        method = "visit_" + node.__class__.__name__
        return getattr(self, method, self.generic)(node)

    def generic(self, node):
        return 0

    def visit_Num(self, n):
        return n.v

    def visit_Add(self, n):
        return self.visit(n.a) + self.visit(n.b)


def names(xs):
    return [type(x).__name__ for x in xs]


class ClassNames(unittest.TestCase):
    def test_names_over_many_classes(self):
        xs = [Num(1), Neg(None), Add(1, 2), 1, "s", None, 2.5, [], {}, (), b"", True]
        want = ["Num", "Neg", "Add", "int", "str", "NoneType", "float", "list", "dict", "tuple", "bytes", "bool"]
        for i in range(N // 4):
            self.assertEqual(names(xs), want)
        self.assertEqual([f"<{type(x).__name__}>" for x in xs[:2]], ["<Num>", "<Neg>"])
        self.assertEqual([x.__class__.__qualname__ for x in xs[:3]], ["Num", "Neg", "Add"])

    def test_rename(self):
        class A:
            pass

        class B:
            pass

        xs = [A(), B(), A()]
        for i in range(N):
            got = names(xs)
        self.assertEqual(got, ["A", "B", "A"])
        A.__name__ = "A2"
        self.assertEqual(names(xs), ["A2", "B", "A2"])
        A.__name__ = "A3"
        for i in range(N):
            got = names(xs)
        self.assertEqual(got, ["A3", "B", "A3"])
        with self.assertRaises(TypeError):
            A.__name__ = 5
        self.assertEqual(names(xs), ["A3", "B", "A3"])
        self.assertEqual(A.__name__, "A3")
        self.assertTrue(A.__qualname__.endswith(".A"))

    def test_dynamic_classes(self):
        made = [type("K%d" % i, (), {}) for i in range(8)]
        xs = [k() for k in made]
        for i in range(N // 4):
            got = names(xs)
        self.assertEqual(got, ["K%d" % i for i in range(8)])

    def test_visitor_dispatch(self):
        ev = Eval()
        tree = Add(Add(Num(1), Num(2)), Add(Num(3), Add(Num(4), Num(5))))
        t = 0
        for i in range(N):
            t += ev.visit(tree)
        self.assertEqual(t, 15 * N)
        nodes = [Num(4), Neg(Num(1)), Num(6)]
        t = 0
        for i in range(N):
            for node in nodes:
                t += ev.visit2(node)
        self.assertEqual(t, 10 * N)
        Eval.visit_Neg = lambda self, n: -self.visit(n.e)
        t = 0
        for i in range(N):
            for node in nodes:
                t += ev.visit2(node)
        self.assertEqual(t, 9 * N)
        del Eval.visit_Neg
        with self.assertRaises(AttributeError):
            ev.visit(nodes[1])


if __name__ == "__main__":
    unittest.main()
