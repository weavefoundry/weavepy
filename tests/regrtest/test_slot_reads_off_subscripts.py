"""Slot members read off list elements in hot loops.

A loop that reads `ys[j].x` reads a `__slots__` member of a receiver on
the stack. Such a read is compiled in line where its site has recorded
the member's place, so these loops run long enough to be compiled and
check what the reads give for one class, several classes, unset members,
classes changed while the loop is warm, and receivers that die at the
read.
"""

import unittest


class P:
    __slots__ = ("x", "y")

    def __init__(self, x, y):
        self.x = x
        self.y = y


class Q:
    __slots__ = ("y", "pad", "x")

    def __init__(self, x, y):
        self.x = x
        self.y = y
        self.pad = None


class Sub(P):
    __slots__ = ("z",)

    def __init__(self, x, y):
        P.__init__(self, x, y)
        self.z = x + y


class Open(P):
    pass


class Plain:
    def __init__(self, x, y):
        self.x = x
        self.y = y


class Hooked:
    __slots__ = ("x", "y")

    def __init__(self, x, y):
        self.x = x
        self.y = y

    def __getattr__(self, name):
        return -5


def keys(n, seed=7):
    out = []
    for _ in range(n):
        seed = (seed * 1103515245 + 12345) & 0x7FFFFFFF
        out.append(seed % 1000)
    return out


def count_less(ys):
    m = len(ys)
    t = 0
    for i in range(m):
        b = i
        for j in range(i + 1, m):
            if ys[j].x < ys[b].x:
                t += 1
    return t


def pair_sum(ys):
    t = 0
    for i in range(len(ys)):
        for j in range(i, len(ys)):
            t += ys[j].x + ys[i].y
    return t


def selection_sort(ys):
    m = len(ys)
    for i in range(m):
        b = i
        for j in range(i + 1, m):
            if ys[j].x < ys[b].x:
                b = j
        ys[i], ys[b] = ys[b], ys[i]
    return ys


def bubble_sort(ys):
    for i in range(len(ys)):
        for j in range(len(ys) - 1 - i):
            if ys[j].x > ys[j + 1].x:
                ys[j], ys[j + 1] = ys[j + 1], ys[j]
    return ys


def insertion_sort(ys):
    for i in range(1, len(ys)):
        v = ys[i]
        j = i - 1
        while j >= 0 and ys[j].x > v.x:
            ys[j + 1] = ys[j]
            j -= 1
        ys[j + 1] = v
    return ys


def total_x(ys, reps):
    t = 0
    for _ in range(reps):
        for j in range(len(ys)):
            t += ys[j].x
    return t


def bump(ys, reps):
    for _ in range(reps):
        for j in range(len(ys)):
            ys[j].x = ys[j].x + ys[j].y
    return ys


def expected_less(xs):
    return sum(
        1 for i in range(len(xs)) for j in range(i + 1, len(xs)) if xs[j] < xs[i]
    )


class OneClass(unittest.TestCase):
    def test_counts_and_sums(self):
        ks = keys(40)
        objs = [P(k, i) for i, k in enumerate(ks)]
        want = expected_less(ks)
        want_sum = sum(
            ks[j] + i for i in range(len(ks)) for j in range(i, len(ks))
        )
        for _ in range(60):
            self.assertEqual(count_less(objs), want)
            self.assertEqual(pair_sum(objs), want_sum)

    def test_sorts(self):
        for sort in (selection_sort, bubble_sort, insertion_sort):
            for rep in range(60):
                ks = keys(30 + rep % 7, seed=rep + 1)
                got = sort([P(k, i) for i, k in enumerate(ks)])
                self.assertEqual([o.x for o in got], sorted(ks), sort.__name__)
                self.assertEqual(sorted(o.y for o in got), list(range(len(ks))))

    def test_stores_between_reads(self):
        objs = [P(i, 2) for i in range(50)]
        bump(objs, 300)
        self.assertEqual([o.x for o in objs], [i + 600 for i in range(50)])
        self.assertEqual({o.y for o in objs}, {2})

    def test_values_of_many_kinds(self):
        vals = [3, 2.5, 10**30, True, -7, 1.0e300, 0]
        objs = [P(v, v) for v in vals] * 6
        want = expected_less(vals * 6)
        for _ in range(40):
            self.assertEqual(count_less(objs), want)
        names = [P("k%02d" % (k % 50), None) for k in keys(40)]
        got = selection_sort(list(names))
        self.assertEqual([o.x for o in got], sorted(o.x for o in names))


class SeveralClasses(unittest.TestCase):
    def test_mixed_layouts(self):
        ks = keys(60)
        kinds = (P, Q, Sub, Open, Plain, Hooked)
        objs = [kinds[i % len(kinds)](k, i) for i, k in enumerate(ks)]
        want = expected_less(ks)
        for _ in range(40):
            self.assertEqual(count_less(objs), want)
        got = bubble_sort(list(objs))
        self.assertEqual([o.x for o in got], sorted(ks))

    def test_second_class_after_warm_up(self):
        ks = keys(40)
        first = [P(k, i) for i, k in enumerate(ks)]
        for _ in range(60):
            self.assertEqual(count_less(first), expected_less(ks))
        for kind in (Q, Sub, Open, Plain, Hooked):
            other = [kind(k, i) for i, k in enumerate(ks)]
            for _ in range(10):
                self.assertEqual(count_less(other), expected_less(ks), kind)
        for _ in range(10):
            self.assertEqual(count_less(first), expected_less(ks))

    def test_class_reassigned(self):
        class A:
            __slots__ = ("x", "y")

        class B:
            __slots__ = ("x", "y")

            def tag(self):
                return "b"

        objs = []
        for i in range(30):
            o = A()
            o.x = i
            o.y = 1
            objs.append(o)
        self.assertEqual(total_x(objs, 200), 200 * sum(range(30)))
        for o in objs[::2]:
            o.__class__ = B
        self.assertEqual(total_x(objs, 200), 200 * sum(range(30)))
        self.assertEqual(objs[0].tag(), "b")


class UnsetAndChanged(unittest.TestCase):
    def test_unset_member_raises(self):
        objs = [P(i, i) for i in range(30)]
        self.assertEqual(total_x(objs, 300), 300 * sum(range(30)))
        del objs[17].x
        with self.assertRaises(AttributeError) as caught:
            total_x(objs, 1)
        self.assertIn("x", str(caught.exception))
        objs[17].x = 17
        self.assertEqual(total_x(objs, 3), 3 * sum(range(30)))

    def test_unset_member_goes_to_the_hook(self):
        objs = [Hooked(i, i) for i in range(30)]
        self.assertEqual(total_x(objs, 300), 300 * sum(range(30)))
        del objs[4].x
        self.assertEqual(total_x(objs, 2), 2 * (sum(range(30)) - 4 - 5))
        self.assertEqual(count_less(objs), expected_less([o.x for o in objs]))

    def test_class_gains_a_property(self):
        class C:
            __slots__ = ("x", "y")

            def __init__(self, x, y):
                self.x = x
                self.y = y

        objs = [C(i, i) for i in range(30)]
        self.assertEqual(total_x(objs, 300), 300 * sum(range(30)))
        C.x = property(lambda self: self.y * 2)
        self.assertEqual(total_x(objs, 4), 4 * 2 * sum(range(30)))
        self.assertEqual(count_less(objs), 0)

    def test_subclass_shadows_the_member(self):
        class C:
            __slots__ = ("x", "y")

            def __init__(self, x, y):
                self.x = x
                self.y = y

        class E(C):
            x = 100

        objs = [C(i, i) for i in range(30)]
        self.assertEqual(total_x(objs, 300), 300 * sum(range(30)))
        mixed = objs[:15] + [E.__new__(E) for _ in range(15)]
        self.assertEqual(total_x(mixed, 5), 5 * (sum(range(15)) + 1500))


class DyingReceivers(unittest.TestCase):
    def test_last_reference_dies_at_the_read(self):
        log = []

        class F:
            __slots__ = ("x", "y")

            def __init__(self, x):
                self.x = x
                self.y = x

            def __del__(self):
                log.append(self.x)

        def fresh(i):
            return [F(i)]

        def run(n):
            t = 0
            for i in range(n):
                t += fresh(i)[0].x + fresh(-i)[0].y
                if len(log) != 2 * (i + 1):
                    return ("late", i, len(log))
            return t

        self.assertEqual(run(3000), 0)
        self.assertEqual(len(log), 6000)
        self.assertEqual(log[:4], [0, 0, 1, -1])

    def test_member_value_outlives_its_owner(self):
        class Box:
            __slots__ = ("x", "y")

        def take(i):
            b = Box()
            b.x = [i, i + 1]
            b.y = "v%d" % i
            return [b]

        def run(n):
            out = []
            for i in range(n):
                out.append((take(i)[0].x, take(i)[0].y))
            return out

        got = run(2000)
        self.assertEqual(got[1999], ([1999, 2000], "v1999"))
        self.assertEqual(sum(len(a) for a, _ in got), 4000)


if __name__ == "__main__":
    unittest.main()
