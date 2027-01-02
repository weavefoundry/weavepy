"""One-operand dunders reached from native code (abs, operator.neg,
math.sqrt's __float__ and __index__), callbacks whose trailing parameters
take their defaults under native drivers, "%s" % obj in compiled loops,
Counter tallies of keys with Python __hash__ and __eq__, and __slots__
members read in a method that first ran under +=."""

import collections
import fractions
import functools
import gc
import math
import operator
import sys
import unittest
import weakref

ROUNDS = 400


def bump(x):
    while x > 30:
        x -= 7
    return x


class Num:
    def __init__(self, i):
        self.i = i

    def __abs__(self):
        return abs(self.i - 10)

    def __neg__(self):
        return Num(-self.i)

    def __pos__(self):
        return Num(self.i + 1000)

    def __invert__(self):
        return Num(~self.i)

    def __float__(self):
        return float(self.i)

    def __index__(self):
        return self.i

    def __str__(self):
        return "n%d" % self.i

    def __repr__(self):
        return "Num(%d)" % self.i


class OnlyIndex:
    def __init__(self, i):
        self.i = i

    def __index__(self):
        return self.i


class Loud:
    def __init__(self, i):
        self.i = i

    def __abs__(self):
        raise ValueError("abs %d" % self.i)

    def __float__(self):
        return "nope"

    def __neg__(self, extra):
        return extra


class Slotted:
    __slots__ = ("x", "y")

    def __init__(self, x, y):
        self.x = x
        self.y = y

    def __iadd__(self, o):
        self.x += o.x
        self.y += o.y
        return self


class HalfSlotted:
    __slots__ = ("x", "y")

    def __init__(self, x):
        self.x = x

    def __iadd__(self, o):
        self.x += o.x
        self.y += o.x
        return self


class Key:
    hashes = 0
    eqs = 0

    def __init__(self, v):
        self.v = v

    def __hash__(self):
        Key.hashes += 1
        return hash(self.v)

    def __eq__(self, o):
        Key.eqs += 1
        return self.v == o.v


class UnaryDunders(unittest.TestCase):
    def test_abs_under_map_and_key(self):
        ns = [Num(i) for i in range(1, 21)]
        want = [abs(i - 10) for i in range(1, 21)]
        for _ in range(ROUNDS):
            self.assertEqual(list(map(abs, ns)), want)
        self.assertEqual([n.i for n in sorted(ns, key=abs)][:3], [10, 9, 11])
        self.assertEqual(max(ns, key=abs).i, 20)

    def test_neg_pos_invert_under_map(self):
        ns = [Num(i) for i in range(1, 9)]
        for _ in range(ROUNDS):
            self.assertEqual([n.i for n in map(operator.neg, ns)], [-i for i in range(1, 9)])
            self.assertEqual([n.i for n in map(operator.pos, ns)], [i + 1000 for i in range(1, 9)])
            self.assertEqual([n.i for n in map(operator.invert, ns)], [~i for i in range(1, 9)])

    def test_float_and_index_under_math(self):
        ns = [Num(i * i) for i in range(1, 9)]
        for _ in range(ROUNDS):
            self.assertEqual(list(map(math.sqrt, ns)), [float(i) for i in range(1, 9)])
        only = [OnlyIndex(i * i) for i in range(1, 9)]
        for _ in range(ROUNDS):
            self.assertEqual(list(map(math.sqrt, only)), [float(i) for i in range(1, 9)])
        self.assertEqual(list(map(float, ns))[:2], [1.0, 4.0])

    def test_errors_keep_their_shape(self):
        ls = [Loud(i) for i in range(4)]
        for _ in range(ROUNDS // 4):
            with self.assertRaises(ValueError) as cm:
                list(map(abs, ls))
            self.assertEqual(str(cm.exception), "abs 0")
            with self.assertRaises(TypeError):
                list(map(math.sqrt, ls))
            with self.assertRaises(TypeError):
                list(map(operator.neg, ls))

    def test_class_changes_are_seen(self):
        class C:
            def __abs__(self):
                return 1

            def __neg__(self):
                return 1

            def __float__(self):
                return 1.0

        xs = [C() for _ in range(8)]
        for _ in range(ROUNDS):
            self.assertEqual(list(map(abs, xs)), [1] * 8)
            self.assertEqual(list(map(operator.neg, xs)), [1] * 8)
            self.assertEqual(list(map(math.sqrt, xs)), [1.0] * 8)
        C.__abs__ = lambda self: 2
        C.__neg__ = lambda self: 3
        C.__float__ = lambda self: 16.0
        self.assertEqual(list(map(abs, xs)), [2] * 8)
        self.assertEqual(list(map(operator.neg, xs)), [3] * 8)
        self.assertEqual(list(map(math.sqrt, xs)), [4.0] * 8)
        del C.__abs__
        with self.assertRaises(TypeError):
            list(map(abs, xs))

        class Eleven:
            def __call__(self):
                return 11

        # (A callable instance is no descriptor: it gets no instance.)
        C.__abs__ = Eleven()
        self.assertEqual(list(map(abs, xs)), [11] * 8)
        C.__abs__ = staticmethod(lambda: 9)
        self.assertEqual(list(map(abs, xs)), [9] * 8)

    def test_instance_attributes_do_not_count(self):
        n = Num(3)
        n.__abs__ = lambda: 99
        n.__neg__ = lambda: 99
        self.assertEqual(abs(n), 7)
        self.assertEqual(list(map(abs, [n] * 3)), [7] * 3)
        self.assertEqual(operator.neg(n).i, -3)

    def test_defaults_on_a_dunder(self):
        class D:
            def __abs__(self, k=5):
                return k

            def __neg__(self, k=6):
                return k

        xs = [D() for _ in range(6)]
        for _ in range(ROUNDS):
            self.assertEqual(list(map(abs, xs)), [5] * 6)
            self.assertEqual(list(map(operator.neg, xs)), [6] * 6)

    def test_trace_sees_the_dunders(self):
        ns = [Num(i) for i in range(1, 6)]
        for _ in range(ROUNDS):
            list(map(abs, ns))
            list(map(operator.neg, ns))
            list(map(math.sqrt, ns))
        seen = []

        def tracer(frame, event, arg):
            if event == "call":
                seen.append(frame.f_code.co_name)
            return None

        sys.settrace(tracer)
        try:
            abs(ns[0])
            operator.neg(ns[1])
            math.sqrt(ns[2])
        finally:
            sys.settrace(None)
        self.assertEqual(seen, ["__abs__", "__neg__", "__init__", "__float__"])


class CallbackDefaults(unittest.TestCase):
    def test_trailing_defaults_under_drivers(self):
        k = 3
        f = lambda x, k=k: bump(x) * k
        xs = list(range(20, 60))
        want = [bump(x) * 3 for x in xs]
        for _ in range(ROUNDS):
            self.assertEqual(list(map(f, xs)), want)
        self.assertEqual(sorted(xs, key=f)[:2], sorted(xs, key=lambda x: bump(x) * 3)[:2])
        self.assertEqual(min(xs, key=f), min(xs, key=lambda x: bump(x) * 3))
        g = lambda a, b=100, c=1000: bump(a) + b + c
        for _ in range(ROUNDS):
            self.assertEqual(list(map(g, xs))[:3], [bump(x) + 1100 for x in xs[:3]])
            self.assertEqual(list(map(g, xs, xs))[:3], [bump(x) + x + 1000 for x in xs[:3]])
            self.assertEqual(functools.reduce(g, [1, 2, 3]), bump(bump(1) + 2 + 1000) + 3 + 1000)

    def test_new_defaults_are_seen(self):
        def f(x, k=2):
            return bump(x) * k

        xs = list(range(10))
        for _ in range(ROUNDS):
            self.assertEqual(list(map(f, xs)), [x * 2 for x in xs])
        f.__defaults__ = (5,)
        self.assertEqual(list(map(f, xs)), [x * 5 for x in xs])
        f.__defaults__ = None
        with self.assertRaises(TypeError):
            list(map(f, xs))
        f.__defaults__ = (7,)
        self.assertEqual(list(map(f, xs)), [x * 7 for x in xs])

    def test_closures_share_code_not_defaults(self):
        def make(k):
            return lambda x, k=k: bump(x) + k

        fs = [make(k) for k in range(4)]
        xs = list(range(12))
        for _ in range(ROUNDS):
            for k, f in enumerate(fs):
                self.assertEqual(list(map(f, xs)), [x + k for x in xs])

    def test_wrong_counts_raise(self):
        f = lambda x, y, k=1: bump(x) + y + k
        xs = list(range(8))
        for _ in range(ROUNDS):
            self.assertEqual(list(map(f, xs, xs)), [2 * x + 1 for x in xs])
        with self.assertRaises(TypeError):
            list(map(f, xs))
        with self.assertRaises(TypeError):
            list(map(f, xs, xs, xs, xs))
        self.assertEqual(list(map(f, xs, xs, xs)), [3 * x for x in xs])

    def test_a_mutable_default_is_shared(self):
        def f(x, acc=[]):
            acc.append(bump(x))
            return len(acc)

        for _ in range(ROUNDS):
            list(map(f, range(5)))
        self.assertEqual(f(0), ROUNDS * 5 + 1)

    def test_a_default_outlives_its_calls(self):
        class Box:
            pass

        b = Box()
        r = weakref.ref(b)

        def f(x, b=b):
            return bump(x) if b is not None else -1

        del b
        for _ in range(ROUNDS):
            self.assertEqual(list(map(f, range(4))), [0, 1, 2, 3])
        gc.collect()
        self.assertIsNotNone(r())
        f.__defaults__ = (None,)
        self.assertEqual(list(map(f, range(4))), [-1] * 4)


class PercentOfInstances(unittest.TestCase):
    def test_str_and_repr_in_a_loop(self):
        ns = [Num(i) for i in range(12)]
        for _ in range(ROUNDS):
            out = []
            for n in ns:
                out.append("%s" % n)
                out.append("%r" % n)
                out.append("%s=%r" % ("k", n))
                out.append("<%5s|%-6r>" % (n, n))
            self.assertEqual(out[:4], ["n0", "Num(0)", "k=Num(0)", "<   n0|Num(0)>"])
            self.assertEqual(out[-4], "n11")

    def test_inside_an_expression(self):
        ns = [Num(i) for i in range(12)]

        def pair(a, b):
            return a + ":" + b

        for _ in range(ROUNDS):
            t = 0
            for i, n in enumerate(ns):
                s = pair("x", "%s" % n)
                t += len(s) + len(["%s" % n, i, "%r" % (n,)])
            self.assertEqual(t, 12 * 3 + sum(len("x:n%d" % i) for i in range(12)))

    def test_errors_in_the_loop(self):
        class Bad:
            def __init__(self, i):
                self.i = i

            def __str__(self):
                if self.i == 5:
                    raise KeyError(self.i)
                if self.i == 7:
                    return 7
                return "b%d" % self.i

        bs = [Bad(i) for i in range(10)]
        for _ in range(ROUNDS):
            got = []
            for b in bs:
                try:
                    got.append("%s" % b)
                except KeyError as e:
                    got.append(("key", e.args[0]))
                except TypeError:
                    got.append("type")
            self.assertEqual(got[4:8], ["b4", ("key", 5), "b6", "type"])
        with self.assertRaises(TypeError):
            for b in bs:
                "%d" % b
        with self.assertRaises(TypeError):
            for b in bs:
                "%s %s" % b

    def test_a_str_subclass_reflects_first(self):
        class R(str):
            def __rmod__(self, other):
                return "rmod(%s)" % str(other)

        class P(str):
            pass

        r, p = R("r"), P("p")
        for _ in range(ROUNDS):
            got = []
            for x in (r, p, r):
                got.append("<%s>" % x)
            self.assertEqual(got, ["rmod(<%s>)", "<p>", "rmod(<%s>)"])

    def test_a_temporary_dies_in_time(self):
        log = []

        class T:
            def __init__(self, i):
                self.i = i

            def __str__(self):
                return "t%d" % self.i

            def __del__(self):
                log.append(self.i)

        for _ in range(ROUNDS // 4):
            del log[:]
            for i in range(6):
                s = "%s" % T(i)
                log.append(s)
            self.assertEqual(log, [x for i in range(6) for x in (i, "t%d" % i)])

    def test_trace_sees_str(self):
        ns = [Num(i) for i in range(4)]

        def run():
            out = []
            for n in ns:
                out.append("%s" % n)
            return out

        for _ in range(ROUNDS):
            run()
        seen = []

        def tracer(frame, event, arg):
            if event == "call":
                seen.append(frame.f_code.co_name)
            return None

        sys.settrace(tracer)
        try:
            run()
        finally:
            sys.settrace(None)
        self.assertEqual(seen, ["run"] + ["__str__"] * 4)


class CounterTallies(unittest.TestCase):
    def test_one_hash_a_key(self):
        keys = [Key(i % 5) for i in range(20)]
        for _ in range(8):
            Key.hashes = Key.eqs = 0
            c = collections.Counter(keys)
            self.assertEqual(Key.hashes, 20)
            self.assertLessEqual(Key.eqs, 30)
            self.assertEqual(sorted(c.values()), [4] * 5)
            Key.hashes = Key.eqs = 0
            c.update(keys)
            self.assertEqual(Key.hashes, 20)
            self.assertEqual(sorted(c.values()), [8] * 5)

    def test_counts_that_are_not_ints(self):
        keys = [Key(i % 3) for i in range(6)]
        c = collections.Counter()
        c[keys[0]] = 2.5
        c[keys[1]] = fractions.Fraction(1, 2)
        c[keys[2]] = 2**70
        c.update(keys)
        got = sorted(((k.v, v) for k, v in c.items()))
        self.assertEqual(got, [(0, 4.5), (1, fractions.Fraction(5, 2)), (2, 2**70 + 2)])

    def test_a_count_whose_add_runs_code(self):
        class Tally:
            def __init__(self, n, owner=None):
                self.n = n
                self.owner = owner

            def __add__(self, k):
                if self.owner is not None:
                    self.owner.clear()
                return Tally(self.n + k)

        c = collections.Counter()
        a, b = Key(1), Key(2)
        c[a] = Tally(10)
        c[b] = Tally(20, c)
        c.update([a, a])
        self.assertEqual(c[a].n, 12)
        c.update([b])
        # (The add cleared the counter; the new count is stored after.)
        self.assertEqual([(k.v, v.n) for k, v in c.items()], [(2, 21)])

    def test_bad_keys_raise(self):
        class NoHash:
            __hash__ = None

        class BadHash:
            def __hash__(self):
                raise RuntimeError("no hash")

        class BadEq:
            def __hash__(self):
                return 1

            def __eq__(self, o):
                raise RuntimeError("no eq")

        with self.assertRaises(TypeError):
            collections.Counter([NoHash()])
        with self.assertRaises(RuntimeError):
            collections.Counter([BadHash()])
        with self.assertRaises(RuntimeError):
            collections.Counter([BadEq(), BadEq()])
        c = collections.Counter([Key(1)])
        with self.assertRaises(RuntimeError):
            c.update([Key(2), BadHash()])
        self.assertEqual(sorted(k.v for k in c), [1, 2])


class NamedTupleOrdering(unittest.TestCase):
    def setUp(self):
        self.Pt = collections.namedtuple("Pt", "x y")
        self.pts = [self.Pt((i * 7) % 5, (i * 3) % 11) for i in range(40)]
        self.raw = [tuple(p) for p in self.pts]

    def test_sorted_min_max(self):
        Pt = self.Pt
        for _ in range(ROUNDS // 4):
            got = sorted(self.pts)
            self.assertEqual([tuple(p) for p in got], sorted(self.raw))
            self.assertTrue(all(type(p) is Pt for p in got))
            self.assertEqual(tuple(min(self.pts)), min(self.raw))
            self.assertEqual(tuple(max(self.pts)), max(self.raw))
            self.assertEqual(
                [tuple(p) for p in sorted(self.pts, reverse=True)],
                sorted(self.raw, reverse=True),
            )
        xs = list(self.pts)
        xs.sort()
        self.assertEqual([tuple(p) for p in xs], sorted(self.raw))

    def test_sort_is_stable_by_identity(self):
        Pt = self.Pt
        a, b, c = Pt(1, 1), Pt(1, 1), Pt(0, 5)
        got = sorted([a, b, c])
        self.assertIs(got[0], c)
        self.assertIs(got[1], a)
        self.assertIs(got[2], b)

    def test_operators(self):
        Pt = self.Pt
        a = Pt(2, 5)
        for _ in range(ROUNDS // 4):
            lt = [p < a for p in self.pts]
            le = [p <= a for p in self.pts]
            gt = [p > a for p in self.pts]
            ge = [p >= a for p in self.pts]
            self.assertEqual(lt, [r < (2, 5) for r in self.raw])
            self.assertEqual(le, [r <= (2, 5) for r in self.raw])
            self.assertEqual(gt, [r > (2, 5) for r in self.raw])
            self.assertEqual(ge, [r >= (2, 5) for r in self.raw])
            self.assertEqual([p < (2, 5) for p in self.pts], lt)
            self.assertEqual([(2, 5) > p for p in self.pts], lt)

    def test_heap_and_bisect(self):
        import bisect
        import heapq

        for _ in range(ROUNDS // 4):
            h = list(self.pts)
            heapq.heapify(h)
            out = [tuple(heapq.heappop(h)) for _ in range(len(h))]
            self.assertEqual(out, sorted(self.raw))
        s = sorted(self.pts)
        rs = sorted(self.raw)
        for p in self.pts:
            self.assertEqual(bisect.bisect_left(s, p), bisect.bisect_left(rs, tuple(p)))
            self.assertEqual(bisect.bisect_right(s, p), bisect.bisect_right(rs, tuple(p)))

    def test_an_override_is_called(self):
        calls = []

        class Rev(self.Pt):
            def __lt__(self, o):
                calls.append("lt")
                return tuple(self) > tuple(o)

        rs = [Rev(i % 3, i) for i in range(9)]
        got = sorted(rs)
        self.assertTrue(calls)
        self.assertEqual([tuple(r) for r in got], sorted((tuple(r) for r in rs), reverse=True))
        del calls[:]
        self.assertTrue(Rev(2, 0) < Rev(1, 0))
        self.assertEqual(calls, ["lt"])
        self.assertEqual(tuple(min(rs)), max(tuple(r) for r in rs))

    def test_a_late_override_is_seen(self):
        class Q(self.Pt):
            pass

        qs = [Q(i % 3, i) for i in range(9)]
        for _ in range(ROUNDS // 4):
            self.assertEqual([tuple(q) for q in sorted(qs)], sorted(tuple(q) for q in qs))
            self.assertTrue(qs[0] < qs[1])
        Q.__lt__ = lambda self, o: tuple(self) > tuple(o)
        self.assertEqual(
            [tuple(q) for q in sorted(qs)], sorted((tuple(q) for q in qs), reverse=True)
        )
        self.assertFalse(qs[0] < qs[1])
        del Q.__lt__
        self.assertTrue(qs[0] < qs[1])

    def test_a_subclass_reflects_first(self):
        seen = []

        class Sub(self.Pt):
            def __gt__(self, o):
                seen.append("gt")
                return True

        base, sub = self.Pt(1, 1), Sub(0, 0)
        for _ in range(8):
            del seen[:]
            self.assertTrue(base < sub)
            self.assertEqual(seen, ["gt"])
            self.assertTrue(sub < base)

    def test_items_that_run_code(self):
        log = []

        class Item:
            def __init__(self, v):
                self.v = v

            def __eq__(self, o):
                log.append("eq")
                return self.v == o.v

            def __lt__(self, o):
                log.append("lt")
                return self.v < o.v

        Pt = self.Pt
        ps = [Pt(Item(i % 3), i) for i in range(6)]
        got = sorted(ps)
        self.assertEqual([(p.x.v, p.y) for p in got], sorted((i % 3, i) for i in range(6)))
        self.assertIn("lt", log)
        with self.assertRaises(TypeError):
            sorted([Pt(1, "a"), Pt(1, 2)])
        with self.assertRaises(TypeError):
            Pt(1, None) < Pt(1, 2)
        nan = float("nan")
        self.assertFalse(Pt(nan, 1) < Pt(nan, 2) and Pt(nan, 2) < Pt(nan, 1))
        n = Pt(nan, 1)
        self.assertTrue(n <= n)
        self.assertEqual(sorted([Pt(2, n), Pt(1, n)])[0].x, 1)

    def test_list_subclass_and_lengths(self):
        class L(list):
            pass

        class T(tuple):
            pass

        self.assertTrue(L([1, 2]) < L([1, 3]))
        self.assertTrue(L([1, 2]) < L([1, 2, 0]))
        self.assertFalse(L([1, 2]) < L([1, 2]))
        ts = [T((2,)), T((1, 5)), T(()), T((1,))]
        self.assertEqual([tuple(t) for t in sorted(ts)], [(), (1,), (1, 5), (2,)])
        self.assertTrue(T((1,)) < T((1, 0)))
        self.assertTrue(T(()) <= T(()))


class SlotReadsUnderIadd(unittest.TestCase):
    def test_iadd_of_slotted_instances(self):
        vs = [Slotted(i, i + 1) for i in range(1, 21)]
        for _ in range(ROUNDS):
            t = Slotted(0, 0)
            for v in vs:
                t += v
            self.assertEqual((t.x, t.y), (210, 230))

    def test_an_unset_slot_raises(self):
        vs = [HalfSlotted(i) for i in range(1, 5)]
        for _ in range(ROUNDS // 4):
            t = HalfSlotted(0)
            with self.assertRaises(AttributeError):
                for v in vs:
                    t += v
            self.assertEqual(t.x, 1)
            t.y = 0
            for v in vs:
                t += v
            self.assertEqual((t.x, t.y), (11, 10))

    def test_a_subclass_with_a_dict(self):
        class Sub(Slotted):
            pass

        vs = [Sub(i, i) for i in range(1, 9)] + [Slotted(1, 1)]
        for _ in range(ROUNDS):
            t = Sub(0, 0)
            t.extra = 5
            for v in vs:
                t += v
            self.assertEqual((t.x, t.y, t.extra), (37, 37, 5))


if __name__ == "__main__":
    unittest.main()
