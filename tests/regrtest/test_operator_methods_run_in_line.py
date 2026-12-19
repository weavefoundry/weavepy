"""Comparison, membership, item-store, unary and reflected operator
methods and __call__ written in Python, called from loops hot enough
to be compiled.

Compiled code runs such a method's body in line, and reads the test a
dataclass's comparison starts with (other.__class__ is self.__class__)
without a call. These loops check the result of each shape, that a
method returning NotImplemented or a value that isn't a bool, one that
raises, one that is replaced and one whose operand changes class all
behave as a call of the method would, and that tracebacks, frame walks
and finalizers see the same things.
"""

import dataclasses
import sys
import traceback
import unittest

N = 6000


class V:
    __slots__ = ("x", "y")

    def __init__(self, x, y):
        self.x = x
        self.y = y

    def __lt__(self, o):
        return self.x < o.x

    def __le__(self, o):
        return self.x <= o.x

    def __gt__(self, o):
        return self.x > o.x

    def __ge__(self, o):
        return self.x >= o.x

    def __eq__(self, o):
        return self.x == o.x and self.y == o.y

    def __ne__(self, o):
        return self.x != o.x or self.y != o.y

    def __hash__(self):
        return hash((self.x, self.y))

    def __contains__(self, v):
        return v == self.x or v == self.y

    def __setitem__(self, i, v):
        if i == 0:
            self.x = v
        else:
            self.y = v

    def __neg__(self):
        return V(-self.x, -self.y)

    def __pos__(self):
        return self

    def __invert__(self):
        return self.x + self.y

    def __rmul__(self, k):
        return V(self.x * k, self.y * k)

    def __radd__(self, k):
        return self.x + k

    def __rsub__(self, k):
        return k - self.x


class Num:
    """Compares with numbers and strings as well as its own kind."""

    def __init__(self, v):
        self.v = v

    def __lt__(self, o):
        if isinstance(o, Num):
            return self.v < o.v
        if isinstance(o, (int, float)):
            return self.v < o
        return NotImplemented

    def __gt__(self, o):
        if isinstance(o, Num):
            return self.v > o.v
        if isinstance(o, (int, float)):
            return self.v > o
        return NotImplemented

    def __eq__(self, o):
        if isinstance(o, Num):
            return self.v == o.v
        if isinstance(o, (int, float)):
            return self.v == o
        return NotImplemented

    __hash__ = None


class Loose:
    """Answers with values that aren't bools."""

    def __init__(self, v):
        self.v = v

    def __lt__(self, o):
        return [self.v] if self.v < o.v else []

    def __eq__(self, o):
        return self.v - o.v

    def __contains__(self, item):
        return item if item in self.v else 0

    def __setitem__(self, k, v):
        self.v[k] = v
        return "ignored"

    def __neg__(self):
        return NotImplemented

    __hash__ = None


class Box:
    def __init__(self, items):
        self.items = list(items)
        self.seen = 0

    def __contains__(self, v):
        self.seen += 1
        return v in self.items

    def __setitem__(self, k, v):
        if k < 0:
            raise IndexError("negative index %d" % k)
        self.items[k] = v


class Sub(V):
    __slots__ = ()

    def __gt__(self, o):
        return "sub-gt"

    def __lt__(self, o):
        return "sub-lt"


class Compare(unittest.TestCase):
    def test_ordering(self):
        a, b = V(1, 2), V(3, 4)
        hits = [0, 0, 0, 0]
        for i in range(N):
            if a < b:
                hits[0] += 1
            if a <= b:
                hits[1] += 1
            if a > b:
                hits[2] += 1
            if a >= b:
                hits[3] += 1
        self.assertEqual(hits, [N, N, 0, 0])

    def test_equality(self):
        a, b, c = V(1, 2), V(1, 2), V(1, 3)
        eq = ne = 0
        for i in range(N):
            if a == b:
                eq += 1
            if a == c:
                eq += 10
            if a != c:
                ne += 1
            if a != b:
                ne += 10
        self.assertEqual((eq, ne), (N, N))

    def test_value_kept(self):
        a, b = V(1, 2), V(3, 4)
        out = []
        for i in range(N):
            r = a < b
            s = b == a
            if i % 1000 == 0:
                out.append((r, s))
        self.assertEqual(out, [(True, False)] * 6)

    def test_changing_operands(self):
        vs = [V(i % 7, i % 3) for i in range(50)]
        lt = eq = 0
        for i in range(N):
            a = vs[i % 50]
            b = vs[(i * 7 + 3) % 50]
            if a < b:
                lt += 1
            if a == b:
                eq += 1
        want_lt = sum(1 for i in range(N)
                      if vs[i % 50].x < vs[(i * 7 + 3) % 50].x)
        want_eq = sum(1 for i in range(N)
                      if (vs[i % 50].x, vs[i % 50].y)
                      == (vs[(i * 7 + 3) % 50].x, vs[(i * 7 + 3) % 50].y))
        self.assertEqual((lt, eq), (want_lt, want_eq))

    def test_against_numbers(self):
        a = Num(5)
        lt = gt = eq = 0
        for i in range(N):
            if a < i % 10:
                lt += 1
            if a > 2.5:
                gt += 1
            if a == i % 10:
                eq += 1
        self.assertEqual((lt, gt, eq), (N * 4 // 10, N, N // 10))

    def test_not_implemented_falls_back(self):
        a = Num(5)
        eq = ne = 0
        for i in range(N):
            if a == "five":
                eq += 1
            if a != "five":
                ne += 1
            if a == None:  # noqa: E711
                eq += 1
        self.assertEqual((eq, ne), (0, N))

    def test_not_implemented_raises(self):
        a = Num(5)
        caught = 0
        for i in range(N):
            try:
                a < "five"
            except TypeError as e:
                caught += 1
                msg = str(e)
        self.assertEqual(caught, N)
        self.assertIn("'<' not supported", msg)
        self.assertIn("'Num' and 'str'", msg)

    def test_reflected_after_not_implemented(self):
        class L:
            def __lt__(self, o):
                return NotImplemented

        class R:
            def __gt__(self, o):
                return "reflected"

        l, r = L(), R()
        out = set()
        for i in range(N):
            out.add(l < r)
        self.assertEqual(out, {"reflected"})

    def test_results_that_are_not_bools(self):
        a, b = Loose(1), Loose(2)
        taken = 0
        vals = set()
        for i in range(N):
            if a < b:
                taken += 1
            if b < a:
                taken += 100
            if a == b:
                taken += 10000
            vals.add(a == b)
            vals.add(repr(a < b))
        self.assertEqual(taken, N + 10000 * N)
        self.assertEqual(vals, {-1, "[1]"})

    def test_subclass_on_the_right_goes_first(self):
        a = V(1, 2)
        s = Sub(0, 0)
        out = set()
        for i in range(N):
            b = s if i > N // 2 else a
            out.add(a < b)
            out.add(a > b)
        self.assertEqual(out, {False, "sub-gt", "sub-lt"})

    def test_method_replaced(self):
        class C:
            def __init__(self, v):
                self.v = v

            def __lt__(self, o):
                return self.v < o.v

        a, b = C(1), C(2)
        n = 0
        for i in range(N):
            if i == N // 2:
                C.__lt__ = lambda self, o: self.v > o.v
            if a < b:
                n += 1
        self.assertEqual(n, N // 2)

    def test_operands_die_after(self):
        dead = []

        class D:
            def __init__(self, v):
                self.v = v

            def __lt__(self, o):
                return self.v < o.v

            def __del__(self):
                dead.append(self.v)

        n = 0
        for i in range(N):
            if D(i) < D(i + 1):
                n += 1
            if len(dead) != 2 * (i + 1):
                self.fail("late finalizer at %d: %d" % (i, len(dead)))
        self.assertEqual(n, N)

    def test_parameter_rebound(self):
        class C:
            def __init__(self, v):
                self.v = v

            def __eq__(self, o):
                o = o.v
                self = self.v
                return self == o

            __hash__ = None

        a, b = C(1), C(1)
        n = 0
        for i in range(N):
            if a == b:
                n += 1
        self.assertEqual(n, N)


class Contains(unittest.TestCase):
    def test_in_and_not_in(self):
        a = V(1, 2)
        hit = miss = 0
        for i in range(N):
            if i % 4 in a:
                hit += 1
            if i % 4 not in a:
                miss += 1
        self.assertEqual((hit, miss), (N // 2, N // 2))

    def test_value_kept(self):
        a = V(1, 2)
        out = set()
        for i in range(N):
            out.add((1 in a, 5 in a, 1 not in a, 5 not in a))
        self.assertEqual(out, {(True, False, False, True)})

    def test_side_effects(self):
        b = Box(range(5))
        n = 0
        for i in range(N):
            if i % 10 in b:
                n += 1
        self.assertEqual((n, b.seen), (N // 2, N))

    def test_results_that_are_not_bools(self):
        a = Loose("abc")
        out = set()
        hit = 0
        for i in range(N):
            r = "b" in a
            s = "z" in a
            t = "z" not in a
            out.add((r, s, t))
            if "c" in a:
                hit += 1
        self.assertEqual(out, {(True, False, True)})
        self.assertEqual(hit, N)

    def test_raises(self):
        class C:
            def __contains__(self, v):
                if v == 3:
                    raise KeyError("three")
                return v < 3

        c = C()
        hit = caught = 0
        for i in range(N):
            try:
                if i % 5 in c:
                    hit += 1
            except KeyError:
                caught += 1
        self.assertEqual((hit, caught), (N * 3 // 5, N // 5))


class StoreItem(unittest.TestCase):
    def test_stores(self):
        a = V(0, 0)
        for i in range(N):
            a[0] = i
            a[1] = i * 2
        self.assertEqual((a.x, a.y), (N - 1, 2 * N - 2))

    def test_keys_and_values(self):
        b = Box([0] * 8)
        for i in range(N):
            b[i % 8] = i
            b[(i + 3) % 8] = str(i)
            b[i & 1] = (i, i)
        want = [0] * 8
        for i in range(N):
            want[i % 8] = i
            want[(i + 3) % 8] = str(i)
            want[i & 1] = (i, i)
        self.assertEqual(b.items, want)

    def test_result_dropped(self):
        a = Loose([0, 0])
        for i in range(N):
            a[i & 1] = i
        self.assertEqual(a.v, [N - 2, N - 1])

    def test_raises(self):
        b = Box([0] * 4)
        caught = 0
        for i in range(N):
            try:
                b[i % 5 - 1] = i
            except IndexError as e:
                caught += 1
                self.assertEqual(str(e), "negative index -1")
        self.assertEqual(caught, N // 5)

    def test_values_die(self):
        dead = []

        class D:
            def __init__(self, v):
                self.v = v

            def __del__(self):
                dead.append(self.v)

        class Drop:
            def __setitem__(self, k, v):
                pass

        d = Drop()
        for i in range(N):
            d[D(-i - 1)] = D(i)
            if len(dead) != 2 * (i + 1):
                self.fail("late finalizer at %d: %d" % (i, len(dead)))

    def test_method_replaced(self):
        class C:
            def __init__(self):
                self.log = 0

            def __setitem__(self, k, v):
                self.log += v

        c = C()
        for i in range(N):
            if i == N // 2:
                C.__setitem__ = lambda self, k, v: None
            c[i] = 1
        self.assertEqual(c.log, N // 2)


class Unary(unittest.TestCase):
    def test_operators(self):
        a = V(1, 2)
        t = 0
        for i in range(N):
            n = -a
            t += n.x + n.y
            self.assertIs(+a, a)
            t += ~a
        self.assertEqual(t, 0)

    def test_not_implemented_is_a_value(self):
        a = Loose(1)
        out = set()
        for i in range(N):
            out.add(-a)
        self.assertEqual(out, {NotImplemented})

    def test_operand_dies(self):
        dead = []

        class D:
            def __init__(self, v):
                self.v = v

            def __neg__(self):
                return -self.v

            def __del__(self):
                dead.append(self.v)

        t = 0
        for i in range(N):
            t += -D(i)
            if len(dead) != i + 1:
                self.fail("late finalizer at %d: %d" % (i, len(dead)))
        self.assertEqual(t, -sum(range(N)))

    def test_changing_class(self):
        class A:
            def __neg__(self):
                return "a"

        class B:
            def __neg__(self):
                return "b"

        xs = [A(), B(), 3, 2.5]
        out = []
        for i in range(N):
            out.append(-xs[i % 4])
        self.assertEqual(out[:4], ["a", "b", -3, -2.5])
        self.assertEqual(out.count("a"), N // 4)


class Reflected(unittest.TestCase):
    def test_operators(self):
        a = V(1, 2)
        t = 0
        for i in range(N):
            m = 3 * a
            t += m.x + m.y
            t += 10 + a
            t += 10 - a
            t += 2.5 + a
        self.assertEqual(t, N * (9 + 11 + 9 + 3.5))

    def test_not_implemented_raises(self):
        class C:
            def __rmul__(self, k):
                return NotImplemented

        c = C()
        caught = 0
        for i in range(N):
            try:
                2 * c
            except TypeError as e:
                caught += 1
                msg = str(e)
        self.assertEqual(caught, N)
        self.assertIn("unsupported operand type(s) for *", msg)
        self.assertIn("'int' and", msg)

    def test_left_changes_kind(self):
        a = V(1, 2)
        ls = [2, 2.0, True]
        t = 0
        for i in range(N):
            t += ls[i % 3] + a
        self.assertEqual(t, N // 3 * (3 + 3.0 + 2))


class Scale:
    def __init__(self, k):
        self.k = k
        self.calls = 0

    def __call__(self, x, y=1):
        self.calls += 1
        return self.k * x * y


class Calls(unittest.TestCase):
    def test_calls(self):
        f = Scale(3)
        t = 0
        for i in range(N):
            t += f(i)
            t += f(i, 2)
            t += f(1, y=i)
        self.assertEqual(t, 3 * sum(range(N)) * 4)
        self.assertEqual(f.calls, 3 * N)

    def test_changing_callee(self):
        def plain(x):
            return -x

        fs = [Scale(2), plain, Scale(5), abs]
        t = 0
        for i in range(N):
            t += fs[i % 4](i)
        want = sum((2 * i, -i, 5 * i, i)[i % 4] for i in range(N))
        self.assertEqual(t, want)

    def test_method_replaced(self):
        class C:
            def __call__(self, x):
                return x + 1

        c = C()
        t = 0
        for i in range(N):
            if i == N // 2:
                C.__call__ = lambda self, x: x - 1
            t += c(0)
        self.assertEqual(t, 0)

    def test_raises_and_frames(self):
        seen = set()

        class C:
            def __call__(self, x):
                f = sys._getframe(1)
                seen.add((f.f_code.co_name, f.f_locals.get("marker")))
                if x < 0:
                    raise ValueError("negative")
                return x

        def run(c):
            marker = "caller"
            t = 0
            for i in range(N):
                try:
                    t += c(i if i % 100 else -1)
                except ValueError:
                    tb = traceback.extract_tb(sys.exc_info()[2])
                    t -= len(tb)
            return t

        want = sum(i for i in range(N) if i % 100) - 2 * (N // 100)
        self.assertEqual(run(C()), want)
        self.assertEqual(seen, {("run", "caller")})

    def test_instance_dies(self):
        dead = []

        class D:
            def __init__(self, v):
                self.v = v

            def __call__(self):
                return self.v

            def __del__(self):
                dead.append(self.v)

        t = 0
        for i in range(N):
            t += D(i)()
            if len(dead) != i + 1:
                self.fail("late finalizer at %d: %d" % (i, len(dead)))
        self.assertEqual(t, sum(range(N)))

    def test_wrong_arguments(self):
        f = Scale(3)
        caught = 0
        for i in range(N):
            try:
                f() if i % 2 else f(1, 2, 3)
            except TypeError:
                caught += 1
        self.assertEqual(caught, N)


@dataclasses.dataclass(order=True)
class Point:
    x: int
    y: int


@dataclasses.dataclass(order=True)
class Point3(Point):
    z: int = 0


class Faker:
    """Claims another class through a property."""

    def __init__(self, cls):
        self._cls = cls
        self.x = 1
        self.y = 2

    @property
    def __class__(self):
        return self._cls


def same(a, b):
    return a.__class__ is b.__class__


def differ(a, b):
    return a.__class__ is not b.__class__


class SameClass(unittest.TestCase):
    def test_dataclass_comparisons(self):
        p, q, r = Point(1, 2), Point(1, 2), Point(1, 3)
        n = 0
        for i in range(N):
            if p == q:
                n += 1
            if p == r:
                n += 100
            if p < r:
                n += 1
            if r <= p:
                n += 100
            if p != r:
                n += 1
        self.assertEqual(n, 3 * N)

    def test_other_kinds(self):
        p = Point(1, 2)
        others = [None, 3, "s", (1, 2), Point3(1, 2), [1, 2], 2.5, {}]
        eq = caught = 0
        for i in range(N):
            o = others[i % 8]
            if p == o:
                eq += 1
            if p != o:
                eq += 100
            try:
                p < o
            except TypeError:
                caught += 1
        self.assertEqual((eq, caught), (100 * N, N))

    def test_plain_tests(self):
        p, q, t = Point(1, 2), Point(3, 4), Point3(1, 2)
        vals = [p, q, t, None, 1, 2, "a", "b", 1.5, True, (1,), [1], {}]
        got = []
        for i in range(N):
            a = vals[i % 13]
            b = vals[(i * 5 + 1) % 13]
            got.append((same(a, b), differ(a, b)))
        want = [(type(vals[i % 13]) is type(vals[(i * 5 + 1) % 13]),
                 type(vals[i % 13]) is not type(vals[(i * 5 + 1) % 13]))
                for i in range(N)]
        self.assertEqual(got, want)

    def test_class_property(self):
        p = Point(1, 2)
        f = Faker(Point)
        g = Faker(int)
        out = []
        for i in range(N):
            out.append((same(f, p), same(p, f), same(g, p), same(g, 3),
                        differ(f, p)))
        self.assertEqual(set(out), {(True, True, False, True, False)})
        hit = 0
        for i in range(N):
            if p == f:
                hit += 1
        self.assertEqual(hit, N)

    def test_class_reassigned(self):
        class A:
            pass

        class B:
            pass

        a, b = A(), A()
        out = []
        for i in range(N):
            if i == N // 2:
                b.__class__ = B
            out.append(same(a, b))
        self.assertEqual(out.count(True), N // 2)
        self.assertEqual(out[N // 2 - 1:N // 2 + 1], [True, False])

    def test_unbound_local(self):
        def run(n, a):
            hits = 0
            for i in range(n):
                if i == n - 1:
                    del a
                try:
                    if a.__class__ is a.__class__:
                        hits += 1
                except UnboundLocalError:
                    hits -= 1000
            return hits

        self.assertEqual(run(N, Point(1, 2)), N - 1 - 1000)


class Pair:
    """Its operator methods use its parts' operator methods."""

    def __init__(self, a, b):
        self.a = a
        self.b = b

    def __lt__(self, o):
        return self.a < o.a

    def __eq__(self, o):
        return self.a == o.a and self.b == o.b

    def __contains__(self, v):
        return v in self.a or v in self.b

    def __setitem__(self, k, v):
        self.a[k] = v
        self.b[k] = -v

    def __neg__(self):
        return Pair(-self.a, -self.b)

    def __rmul__(self, k):
        return Pair(k * self.a, k * self.b)

    def before(self, o):
        return self.a < o.a

    def holds(self, v):
        return v in self.a

    def put(self, k, v):
        self.a[k] = v

    __hash__ = None


class Nested(unittest.TestCase):
    def test_operators(self):
        p = Pair(V(1, 2), V(3, 4))
        q = Pair(V(2, 2), V(3, 4))
        r = Pair(V(1, 2), V(3, 4))
        n = 0
        for i in range(N):
            if p < q:
                n += 1
            if q < p:
                n += 100
            if p == r:
                n += 1
            if p == q:
                n += 100
            if 4 in p:
                n += 1
            if 9 in p:
                n += 100
        self.assertEqual(n, 3 * N)

    def test_stores_and_values(self):
        p = Pair(V(1, 2), V(3, 4))
        t = 0
        for i in range(N):
            p[i & 1] = i
            m = -p
            t += m.a.x + m.b.y
            d = 2 * p
            t += d.a.y - d.b.y
        self.assertEqual((p.a.x, p.a.y, p.b.x, p.b.y),
                         (N - 2, N - 1, 2 - N, 1 - N))
        want = 0
        a, b = [1, 2], [3, 4]
        for i in range(N):
            a[i & 1] = i
            b[i & 1] = -i
            want += -a[0] - b[1] + 2 * a[1] - 2 * b[1]
        self.assertEqual(t, want)

    def test_methods(self):
        p = Pair(V(1, 2), V(3, 4))
        q = Pair(V(2, 2), V(3, 4))
        n = 0
        for i in range(N):
            if p.before(q):
                n += 1
            if p.holds(i % 4):
                n += 1
            p.put(1, 2)
        self.assertEqual(n, N + N // 2)

    def test_inner_answer_is_not_a_bool(self):
        p = Pair(Loose(1), Loose(1))
        q = Pair(Loose(2), Loose(1))
        out = set()
        n = 0
        for i in range(N):
            out.add(repr(p < q))
            out.add(repr(p.before(q)))
            out.add(p == q)
            if q < p:
                n += 1
            if p == p:
                n += 100
        self.assertEqual(out, {"[1]", 0})
        self.assertEqual(n, 0)

    def test_inner_not_implemented(self):
        p = Pair(Num(1), Num(1))
        q = Pair("one", Num(1))
        n = caught = 0
        for i in range(N):
            if p == q:
                n += 1
            try:
                p < q
            except TypeError:
                caught += 1
        self.assertEqual((n, caught), (0, N))

    def test_inner_raises(self):
        class Bad:
            def __lt__(self, o):
                raise ValueError("bad order")

        p = Pair(V(1, 2), None)
        q = Pair(V(2, 2), None)
        b = Pair(Bad(), None)
        names = None
        for i in range(N):
            try:
                (b if i == N - 1 else p) < q
            except ValueError:
                tb = traceback.extract_tb(sys.exc_info()[2])
                names = [f.name for f in tb]
        self.assertEqual(names, ["test_inner_raises", "__lt__", "__lt__"])

    def test_frames(self):
        seen = set()

        class Leaf:
            def __lt__(self, o):
                f = sys._getframe(1)
                g = f.f_back
                seen.add((f.f_code.co_name, g.f_code.co_name,
                          g.f_locals.get("marker")))
                return True

        def walk(p, q):
            marker = "outer"
            n = 0
            for i in range(N):
                if p < q:
                    n += 1
            return n

        self.assertEqual(walk(Pair(Leaf(), 0), Pair(Leaf(), 0)), N)
        self.assertEqual(seen, {("__lt__", "walk", "outer")})


class Observed(unittest.TestCase):
    def test_traceback(self):
        class C:
            def __init__(self, v):
                self.v = v

            def __lt__(self, o):
                return self.v < o.v  # the failing line

            def __contains__(self, v):
                return v.missing

            def __setitem__(self, k, v):
                self.v = k.missing

            def __neg__(self):
                return self.v.missing

        a, b = C(1), C(2)
        bad = C("s")

        def run(kind, x, y):
            n = 0
            for i in range(N):
                try:
                    if kind == 0:
                        x < (y if i < N - 1 else bad)
                    elif kind == 1:
                        (i if i < N - 1 else 0) in x
                    elif kind == 2:
                        x[i if i < N - 1 else 0] = 1
                    else:
                        -x
                except AttributeError:
                    n += 1
                    if i == N - 1:
                        return traceback.extract_tb(sys.exc_info()[2])
                except TypeError:
                    return traceback.extract_tb(sys.exc_info()[2])
            return n

        tb = run(0, a, b)
        self.assertEqual([f.name for f in tb], ["run", "__lt__"])
        self.assertIn("the failing line", tb[-1].line)

        class I(int):
            missing = False

        tb = run(1, C(I(1)), None)
        self.assertEqual([f.name for f in tb], ["run", "__contains__"])
        tb = run(2, C(1), None)
        self.assertEqual([f.name for f in tb], ["run", "__setitem__"])
        tb = run(3, C(1), None)
        self.assertEqual([f.name for f in tb], ["run", "__neg__"])

    def test_frames(self):
        seen = set()

        class C:
            def __eq__(self, o):
                f = sys._getframe(1)
                seen.add((f.f_code.co_name, f.f_locals.get("marker")))
                return True

            def __contains__(self, v):
                f = sys._getframe(1)
                seen.add((f.f_code.co_name, f.f_locals.get("marker")))
                return True

            def __setitem__(self, k, v):
                f = sys._getframe(1)
                seen.add((f.f_code.co_name, f.f_locals.get("marker")))

            def __neg__(self):
                f = sys._getframe(1)
                seen.add((f.f_code.co_name, f.f_locals.get("marker")))
                return 0

            __hash__ = None

        def walk(a, b):
            marker = "here"
            n = 0
            for i in range(N):
                if a == b:
                    n += 1
                if i in a:
                    n += 1
                a[i] = i
                n += -a
            return n

        self.assertEqual(walk(C(), C()), 2 * N)
        self.assertEqual(seen, {("walk", "here")})

    def test_recursion(self):
        class C:
            def __init__(self, depth):
                self.depth = depth

            def __lt__(self, o):
                if self.depth == 0:
                    return True
                return C(self.depth - 1) < o

        n = 0
        for i in range(600):
            if C(20) < C(0):
                n += 1
        self.assertEqual(n, 600)

        class Deep:
            def __lt__(self, o):
                return self < o

        with self.assertRaises(RecursionError):
            Deep() < Deep()

    def test_tracing(self):
        a, b = V(1, 2), V(3, 4)
        calls = []

        def run(n):
            t = 0
            for i in range(n):
                if a < b:
                    t += 1
                if 2 in a:
                    t += 1
                a[1] = 2
            return t

        self.assertEqual(run(N), 2 * N)

        def prof(frame, event, arg):
            if event == "call":
                calls.append(frame.f_code.co_name)

        sys.setprofile(prof)
        try:
            run(3)
        finally:
            sys.setprofile(None)
        self.assertEqual(calls, ["run"] + ["__lt__", "__contains__",
                                           "__setitem__"] * 3)


if __name__ == "__main__":
    unittest.main()
