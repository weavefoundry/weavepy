"""Loops over lists of objects, whose compiled code keeps one reference
for the item and moves it along: the loop variable has to act as if each
item had one of its own."""

import gc
import sys
import threading
import unittest
import weakref

ROUNDS = 400


class Item:
    def __init__(self, i):
        self.i = i
        self.n = 0
        self.f = i * 0.5
        self.link = None

    def bump(self):
        self.n += 1
        return self.n

    def get(self):
        return self.i

    def add(self, other):
        self.n += other.i


class Other:
    def __init__(self, i):
        self.n = 7
        self.i = i + 1000

    def bump(self):
        self.n += 2
        return self.n

    def get(self):
        return -self.i


class Slotted:
    __slots__ = ("i", "n")

    def __init__(self, i):
        self.i = i
        self.n = 0

    def bump(self):
        self.n += 1
        return self.n


def items(n, cls=Item):
    return [cls(i) for i in range(n)]


class Steps(unittest.TestCase):
    def test_methods_and_fields(self):
        def run(xs, rounds):
            total = 0
            for _ in range(rounds):
                for t in xs:
                    total += t.bump() + t.i
                    t.f += 0.5
            return total

        for cls in (Item, Slotted):
            xs = items(9, cls)
            if cls is Slotted:
                def go(xs, rounds):
                    total = 0
                    for _ in range(rounds):
                        for t in xs:
                            total += t.bump() + t.i
                    return total
            else:
                go = run
            got = go(xs, ROUNDS)
            self.assertEqual(
                got, 9 * ROUNDS * (ROUNDS + 1) // 2 + 36 * ROUNDS)
            self.assertEqual([x.n for x in xs], [ROUNDS] * 9)

    def test_mixed_classes(self):
        def run(xs, rounds):
            total = 0
            for _ in range(rounds):
                for t in xs:
                    total += t.get()
            return total

        a = items(5)
        self.assertEqual(run(a, ROUNDS), 10 * ROUNDS)
        b = [Item(1), Other(2), Item(3), Other(4), Other(5), Item(6)]
        want = 1 - 1002 + 3 - 1004 - 1005 + 6
        self.assertEqual(run(b, ROUNDS), want * ROUNDS)
        self.assertEqual(run(a, 3), 30)

    def test_none_and_scalars_among_the_items(self):
        def run(xs, rounds):
            total = 0
            for _ in range(rounds):
                for t in xs:
                    if t is not None:
                        total += t.i
            return total

        xs = items(6)
        self.assertEqual(run(xs, ROUNDS), 15 * ROUNDS)
        xs[2] = None
        xs[4] = None
        self.assertEqual(run(xs, ROUNDS), 9 * ROUNDS)
        xs[5] = 3
        with self.assertRaises(AttributeError):
            run(xs, 2)

    def test_the_counts_stay_right(self):
        def run(xs, rounds):
            total = 0
            for _ in range(rounds):
                for t in xs:
                    total += t.i
            return total

        xs = items(7)
        before = [sys.getrefcount(x) for x in xs]
        for _ in range(4):
            run(xs, ROUNDS)
        self.assertEqual([sys.getrefcount(x) for x in xs], before)
        same = [xs[3]] * 12
        run(same, ROUNDS)
        self.assertEqual(sys.getrefcount(xs[3]), before[3] + 12)
        del same
        self.assertEqual([sys.getrefcount(x) for x in xs], before)


class Escapes(unittest.TestCase):
    def test_the_best_item(self):
        def best(xs, rounds):
            top = None
            for _ in range(rounds):
                top = xs[0]
                for t in xs:
                    if t.f > top.f:
                        top = t
            return top

        xs = items(9)
        xs[4].f = 99.0
        self.assertIs(best(xs, ROUNDS), xs[4])

    def test_the_item_before(self):
        def pairs(xs, rounds):
            total = 0
            for _ in range(rounds):
                prev = xs[-1]
                for t in xs:
                    total += t.i * 10 + prev.i
                    prev = t
            return total

        xs = items(5)
        want = sum(x.i * 10 + xs[k - 1].i for k, x in enumerate(xs))
        self.assertEqual(pairs(xs, ROUNDS), want * ROUNDS)

    def test_swapped_with_the_item_before(self):
        def swaps(xs, rounds):
            total = 0
            for _ in range(rounds):
                prev = xs[0]
                for t in xs:
                    t, prev = prev, t
                    total = (total * 3 + t.i * 7 + prev.i) % 1000003
            return total

        def plain(ids, rounds):
            total = 0
            for _ in range(rounds):
                prev = ids[0]
                for t in ids:
                    t, prev = prev, t
                    total = (total * 3 + t * 7 + prev) % 1000003
            return total

        xs = items(7)
        self.assertEqual(
            swaps(xs, ROUNDS), plain([x.i for x in xs], ROUNDS))

    def test_a_conditional_value(self):
        def pick(xs, rounds):
            total = 0
            for _ in range(rounds):
                kept = xs[0]
                for t in xs:
                    kept = t if t.i % 3 == 1 else kept
                    total += kept.i * 2 + t.i
            return total

        def plain(ids, rounds):
            total = 0
            for _ in range(rounds):
                kept = ids[0]
                for t in ids:
                    kept = t if t % 3 == 1 else kept
                    total += kept * 2 + t
            return total

        xs = items(8)
        self.assertEqual(
            pick(xs, ROUNDS), plain([x.i for x in xs], ROUNDS))

    def test_after_the_loop(self):
        def last(xs, rounds):
            seen = 0
            for _ in range(rounds):
                for t in xs:
                    seen += t.i
                u = t
                for t in xs:
                    if t.i == 2:
                        break
                seen += u.i * 100 + t.i * 1000
            return seen, u, t

        xs = items(6)
        seen, u, t = last(xs, ROUNDS)
        self.assertEqual(seen, (15 + 500 + 2000) * ROUNDS)
        self.assertIs(u, xs[5])
        self.assertIs(t, xs[2])

    def test_kept_in_containers_and_fields(self):
        def link(xs, rounds):
            out = []
            for k in range(rounds):
                out = []
                prev = None
                for t in xs:
                    out.append(t)
                    t.link = prev
                    prev = t
            return out

        xs = items(6)
        out = link(xs, ROUNDS)
        self.assertEqual(out, xs)
        self.assertIsNone(xs[0].link)
        for a, b in zip(xs, xs[1:]):
            self.assertIs(b.link, a)

    def test_returned_and_raised(self):
        def find(xs, want):
            for t in xs:
                if t.i == want:
                    return t
            return None

        def fail(xs, want):
            for t in xs:
                if t.i == want:
                    raise ValueError(t)

        xs = items(12)
        for k in range(ROUNDS):
            self.assertIs(find(xs, k % 13), xs[k % 13] if k % 13 < 12 else None)
        for k in range(ROUNDS // 4):
            try:
                fail(xs, k % 12)
            except ValueError as e:
                self.assertIs(e.args[0], xs[k % 12])
            else:
                self.fail("nothing raised")


class Assigned(unittest.TestCase):
    def test_the_variable_assigned_in_the_body(self):
        def run(xs, ys, rounds):
            total = 0
            for _ in range(rounds):
                k = 0
                for t in xs:
                    total += t.get()
                    t = ys[k]
                    total += t.get() * 3
                    k += 1
            return total

        xs = items(5)
        ys = [Other(i) for i in range(5)]
        want = sum(x.get() for x in xs) + 3 * sum(y.get() for y in ys)
        self.assertEqual(run(xs, ys, ROUNDS), want * ROUNDS)
        mixed = [Item(3), Other(1), Item(4), Other(0), Item(1)]
        want = (sum(x.get() for x in xs)
                + 3 * sum(y.get() for y in mixed))
        self.assertEqual(run(xs, mixed, ROUNDS), want * ROUNDS)

    def test_one_variable_for_two_loops(self):
        def run(xs, ys, rounds):
            total = 0
            for _ in range(rounds):
                for t in xs:
                    total += t.get()
                    for t in ys:
                        total += t.get() * 2
                    total += t.get() * 5
            return total

        def slow(xs, ys):
            total = 0
            for a in list(xs):
                total += type(a).get(a)
                for b in list(ys):
                    total += type(b).get(b) * 2
                total += type(b).get(b) * 5
            return total

        xs = items(4)
        for ys in ([Other(i) for i in range(3)],
                   [Item(8), Other(3), Item(9)]):
            self.assertEqual(
                run(xs, ys, ROUNDS), slow(xs, ys) * ROUNDS)

    def test_every_pair(self):
        def run(xs, rounds):
            total = 0
            for _ in range(rounds):
                for a in xs:
                    for b in xs:
                        if a is not b:
                            total += a.i * b.i
            return total

        xs = items(6)
        want = sum(a * b for a in range(6) for b in range(6) if a != b)
        self.assertEqual(run(xs, ROUNDS // 2), want * (ROUNDS // 2))

    def test_several_lists_at_once(self):
        def run(xs, ys, rounds):
            total = 0
            for _ in range(rounds):
                for a, b in zip(xs, ys):
                    total += a.i * 10 + b.i
                total += a.i * 1000 + b.i
            return total

        xs, ys = items(7), items(5)
        want = sum(i * 11 for i in range(5)) + 4004
        self.assertEqual(run(xs, ys, ROUNDS), want * ROUNDS)
        # (Of the longer list, first, one more item has gone by.)
        self.assertEqual(run(ys, xs, ROUNDS), want * ROUNDS)


class Changes(unittest.TestCase):
    def test_a_list_that_shrinks_and_grows(self):
        def run(xs):
            seen = 0
            for t in xs:
                seen += t.i
                if t.n == 1:
                    xs.pop()
                elif t.n == 2:
                    xs.append(Item(100))
                t.n = 0
            return seen

        for _ in range(ROUNDS):
            xs = items(8)
            xs[1].n = 1
            xs[3].n = 2
            self.assertEqual(run(xs), sum(range(7)) + 100)

    def test_items_that_go_while_they_are_held(self):
        def run(xs):
            total = 0
            k = 0
            for t in xs:
                xs[k] = None
                total += t.i
                k += 1
            return total

        for _ in range(ROUNDS):
            xs = items(9)
            refs = [weakref.ref(x) for x in xs]
            self.assertEqual(run(xs), 36)
            self.assertEqual(xs, [None] * 9)
            gc.collect(0)
            self.assertEqual([r() for r in refs], [None] * 9)

    def test_finalizers(self):
        log = []

        class Final:
            def __init__(self, i):
                self.i = i

            def __del__(self):
                log.append(self.i)

        def run(xs):
            total = 0
            k = 0
            for t in xs:
                xs[k] = None
                total += t.i
                k += 1
            return total

        for _ in range(ROUNDS // 4):
            del log[:]
            self.assertEqual(run([Final(i) for i in range(5)]), 10)
            gc.collect(0)
            self.assertEqual(sorted(log), [0, 1, 2, 3, 4])

    def test_a_class_that_changes(self):
        class Shape:
            def __init__(self, i):
                self.i = i

            def get(self):
                return self.i

        def run(xs, rounds):
            total = 0
            for _ in range(rounds):
                for t in xs:
                    total += t.get()
            return total

        xs = [Shape(i) for i in range(6)]
        self.assertEqual(run(xs, ROUNDS), 15 * ROUNDS)
        xs[2].get = lambda: 50
        self.assertEqual(run(xs, ROUNDS), 63 * ROUNDS)
        Shape.get = lambda self: self.i + 1
        self.assertEqual(run(xs, ROUNDS), 68 * ROUNDS)
        xs[3].__dict__["i"] = 1000
        self.assertEqual(run(xs, ROUNDS), 1065 * ROUNDS)
        del xs[2].get
        self.assertEqual(run(xs, ROUNDS), 1018 * ROUNDS)

    def test_a_method_that_changes_the_class_midway(self):
        class Shape:
            def __init__(self, i):
                self.i = i
                self.n = 0

            def step(self):
                self.n += 1
                if self.i == 3 and self.n == 300:
                    Shape.step = Shape.after

            def after(self):
                self.n += 1000

        def run(xs, rounds):
            for _ in range(rounds):
                for t in xs:
                    t.step()

        xs = [Shape(i) for i in range(6)]
        run(xs, 301)
        self.assertEqual(
            [x.n for x in xs], [1300] * 4 + [2299] * 2)

    def test_items_of_another_layout(self):
        def run(xs, rounds):
            total = 0
            for _ in range(rounds):
                for t in xs:
                    t.n += 1
                    total += t.n
            return total

        xs = items(4)
        odd = Item.__new__(Item)
        odd.n = 5
        odd.i = 2
        xs.append(odd)
        want = 0
        ns = [x.n for x in xs]
        for _ in range(ROUNDS):
            for k in range(5):
                ns[k] += 1
                want += ns[k]
        self.assertEqual(run(xs, ROUNDS), want)
        self.assertEqual([x.n for x in xs], ns)
        self.assertEqual(vars(odd), {"n": 5 + ROUNDS, "i": 2})


class Around(unittest.TestCase):
    def test_generators(self):
        def gen(xs, rounds):
            for _ in range(rounds):
                for t in xs:
                    t.n += 1
                    yield t

        xs = items(5)
        total = 0
        for t in gen(xs, ROUNDS):
            total += t.i
        self.assertEqual(total, 10 * ROUNDS)
        self.assertEqual([x.n for x in xs], [ROUNDS] * 5)
        two = list(zip(gen(xs, 3), gen(xs[::-1], 3)))
        self.assertEqual(
            [(a.i, b.i) for a, b in two], [(i, 4 - i) for i in range(5)] * 3)

    def test_strings_and_tuples(self):
        def words(xs, rounds):
            total = 0
            for _ in range(rounds):
                for w in xs:
                    total += len(w)
            return total

        self.assertEqual(
            words(["a", "bc", "", "def" * 40], ROUNDS), 123 * ROUNDS)
        self.assertEqual(
            words([(1,), (2, 3), (), (4, 5, 6)], ROUNDS), 6 * ROUNDS)

        def firsts(xs, rounds):
            out = None
            for _ in range(rounds):
                out = []
                for t in xs:
                    out.append(t)
            return out

        xs = [(i, str(i)) for i in range(5)]
        self.assertEqual(firsts(xs, ROUNDS), xs)

    def test_recursion_through_the_loop(self):
        class Node:
            def __init__(self, i, kids):
                self.i = i
                self.kids = kids

        def total(node):
            t = node.i
            for k in node.kids:
                t += total(k)
            return t

        tree = Node(1, [Node(i, [Node(j, []) for j in range(4)])
                        for i in range(5)])
        for _ in range(ROUNDS):
            self.assertEqual(total(tree), 1 + 10 + 5 * 6)

    def test_an_error_partway(self):
        def run(xs, rounds):
            total = 0
            for _ in range(rounds):
                for t in xs:
                    total += 100 // t.i
            return total

        xs = [Item(i) for i in (1, 2, 5)]
        self.assertEqual(run(xs, ROUNDS), 170 * ROUNDS)
        xs.append(Item(0))
        try:
            run(xs, 5)
        except ZeroDivisionError as e:
            frame = e.__traceback__.tb_next.tb_frame
            self.assertIs(frame.f_locals["t"], xs[3])
            self.assertEqual(frame.f_locals["total"], 170)
        else:
            self.fail("nothing raised")

    def test_threads(self):
        def run(xs, rounds):
            total = 0
            for _ in range(rounds):
                for t in xs:
                    total += t.get()
            return total

        xs = items(50)
        out = []
        ts = [threading.Thread(target=lambda: out.append(run(xs, ROUNDS)))
              for _ in range(4)]
        for t in ts:
            t.start()
        out.append(run(xs, ROUNDS))
        for t in ts:
            t.join()
        self.assertEqual(out, [1225 * ROUNDS] * 5)
        del t, ts
        base = sys.getrefcount(Item(1))
        self.assertEqual(
            [sys.getrefcount(x) - base for x in xs], [1] * 50)


class Holder:
    def __init__(self, xs):
        self.xs = xs
        self.dt = 0.25
        self.total = 0.0
        self.seen = 0

    def step(self):
        for p in self.xs:
            p.f += self.dt * p.i
            self.total += p.f

    def count(self):
        for p in self.xs:
            p.n += 1
            self.seen += p.n

    def numbered(self):
        out = 0
        for k, p in enumerate(self.xs):
            out += k * p.i
        return out

    def names(self):
        out = 0
        for p in self.xs:
            out += p.get()
        return out


class HeldLists(unittest.TestCase):
    """Loops over a list an attribute holds."""

    def test_step(self):
        xs = items(7)
        h = Holder(xs)
        fs = [t.f for t in xs]
        total = 0.0
        for _ in range(ROUNDS):
            h.step()
            for k in range(7):
                fs[k] += 0.25 * k
                total += fs[k]
        self.assertEqual([t.f for t in xs], fs)
        self.assertEqual(h.total, total)

    def test_other_lists_and_classes(self):
        h = Holder(items(5))
        for _ in range(ROUNDS):
            h.count()
        first = h.xs
        self.assertEqual([t.n for t in first], [ROUNDS] * 5)
        h.xs = [Other(i) for i in range(5)]
        h.count()
        self.assertEqual([t.n for t in h.xs], [8] * 5)
        self.assertEqual([t.n for t in first], [ROUNDS] * 5)
        h.xs = [Slotted(1), Item(2), Other(3), Item(4), Slotted(5)]
        for _ in range(ROUNDS):
            h.count()
        self.assertEqual(
            [t.n for t in h.xs],
            [ROUNDS, ROUNDS, ROUNDS + 7, ROUNDS, ROUNDS],
        )
        h.xs = (Item(1), Item(2))
        h.count()
        self.assertEqual([t.n for t in h.xs], [1, 1])
        h.xs = {1: Item(3)}.values()
        h.count()
        self.assertEqual([t.n for t in h.xs], [1])
        h.xs = []
        h.count()

    def test_number_of_items_and_methods(self):
        h = Holder(items(6))
        for _ in range(ROUNDS):
            self.assertEqual(h.numbered(), 55)
            self.assertEqual(h.names(), 15)
        h.xs.append(Other(1))
        self.assertEqual(h.numbered(), 55 + 6 * 1001)
        self.assertEqual(h.names(), 15 - 1001)

    def test_item_without_the_field(self):
        h = Holder(items(4))
        for _ in range(ROUNDS):
            h.count()
        del h.xs[2].n
        before = h.seen
        with self.assertRaises(AttributeError):
            h.count()
        self.assertEqual(h.xs[0].n, ROUNDS + 1)
        self.assertEqual(h.xs[3].n, ROUNDS)
        self.assertEqual(h.seen, before + 2 * (ROUNDS + 1))
        h.xs[2] = None
        with self.assertRaises(AttributeError):
            h.count()
        self.assertEqual(h.xs[1].n, ROUNDS + 2)

    def test_list_replaced_inside_the_loop(self):
        class Swapper:
            def __init__(self):
                self.xs = items(5)
                self.at = -1

            def run(self):
                out = 0
                for p in self.xs:
                    if p.i == self.at:
                        self.xs = [Item(50)]
                    out += p.i
                    p.n += 1
                return out

        s = Swapper()
        for _ in range(ROUNDS):
            self.assertEqual(s.run(), 10)
        old = s.xs
        s.at = 2
        self.assertEqual(s.run(), 10)
        self.assertEqual([t.n for t in old], [ROUNDS + 1] * 5)
        self.assertEqual(s.run(), 50)

    def test_class_changed_inside_the_loop(self):
        class Local(Item):
            pass

        h = Holder([Local(i) for i in range(4)])
        for _ in range(ROUNDS):
            h.count()
        log = []

        def set_n(self, v):
            log.append((self.i, v))

        Local.n = property(lambda self: 5, set_n)
        h.count()
        self.assertEqual(log, [(i, 6) for i in range(4)])
        del Local.n
        h.count()
        self.assertEqual([t.n for t in h.xs], [ROUNDS + 1] * 4)

    def test_nested_attributes(self):
        class Outer:
            def __init__(self, h):
                self.h = h

            def run(self):
                out = 0
                for p in self.h.xs:
                    p.n += 2
                    out += p.i
                return out

        o = Outer(Holder(items(5)))
        for _ in range(ROUNDS):
            self.assertEqual(o.run(), 10)
        self.assertEqual([t.n for t in o.h.xs], [2 * ROUNDS] * 5)
        o.h = Holder([Other(0)])
        self.assertEqual(o.run(), 1000)
        self.assertEqual(o.h.xs[0].n, 9)


class Both:
    def __init__(self, i):
        self.i = i
        self.f = i * 0.5
        self.r = 10 - i

    def beats(self, other):
        return self.f < other.f and self.r > other.r

    def either(self, k):
        return self.i < k or self.f > k

    def pick(self, k):
        return self.i if self.i < k else k

    def kept(self, k):
        return self.i and k

    def between(self, a, b):
        return a <= self.i < b


class ShortCircuits(unittest.TestCase):
    """Methods whose result comes from one of two branches."""

    def test_methods(self):
        def beats(xs):
            c = 0
            for a in xs:
                for b in xs:
                    if a.beats(b):
                        c += 1
            return c

        def rest(xs, k):
            out = 0
            for a in xs:
                if a.either(k):
                    out += 1
                out += 100 * a.pick(k)
                out += 10000 * a.kept(k)
                if a.between(1, k):
                    out += 1000000
            return out

        xs = [Both(i) for i in range(8)]
        want = sum(1 for a in xs for b in xs if a.f < b.f and a.r > b.r)

        def plain(k):
            out = 0
            for i in range(8):
                out += (i < k or i * 0.5 > k) + 100 * min(i, k)
                out += 10000 * (i and k) + 1000000 * (1 <= i < k)
            return out

        for _ in range(ROUNDS):
            self.assertEqual(beats(xs), want)
            for k in (0, 2, 5):
                self.assertEqual(rest(xs, k), plain(k))
        xs[3].f = 1 << 70
        self.assertEqual(
            beats(xs),
            sum(1 for a in xs for b in xs if a.f < b.f and a.r > b.r),
        )


class ManyLists(unittest.TestCase):
    """zip() over lists of objects."""

    def test_uneven_lists(self):
        def run(a, b, c):
            out = 0
            p = q = r = None
            for p, q, r in zip(a, b, c):
                out += p.i * q.i + r.i
            return out, p, q, r

        for na, nb, nc in [(5, 5, 5), (5, 3, 4), (5, 4, 3), (2, 6, 6), (4, 0, 3)]:
            a, b, c = items(na), items(nb), items(nc)
            n = min(na, nb, nc)
            want = sum(i * i + i for i in range(n))
            for _ in range(ROUNDS):
                out, p, q, r = run(a, b, c)
                self.assertEqual(out, want)
            if n:
                self.assertIs(p, a[n - 1])
                self.assertIs(q, b[n - 1])
                self.assertIs(r, c[n - 1])
            else:
                self.assertIsNone(p)

    def test_odd_item_midway(self):
        def run(a, b):
            out = 0
            p = q = None
            try:
                for p, q in zip(a, b):
                    out += p.n * q.i
            except AttributeError:
                return out, p, q
            return out

        a, b = items(6), items(6)
        for t in a:
            t.n = 2
        for _ in range(ROUNDS):
            self.assertEqual(run(a, b), 30)
        b[4] = None
        out, p, q = run(a, b)
        self.assertEqual(out, 12)
        self.assertIs(p, a[4])
        self.assertIsNone(q)
        b[4] = Other(4)
        self.assertEqual(run(a, b), 12 + 2 * 1004 + 10)

    def test_references_let_go(self):
        def run(a, b):
            out = 0
            for p, q in zip(a, b):
                p.n += q.i
                out += p.n
            return out

        a, b = items(5), items(4)
        for _ in range(ROUNDS):
            run(a, b)
        counts = [sys.getrefcount(t) for t in a + b]
        self.assertEqual(len(set(counts)), 1, counts)
        refs = [weakref.ref(t) for t in a + b]
        del a, b
        gc.collect()
        self.assertEqual([r() for r in refs], [None] * 9)


class Names(unittest.TestCase):
    """Strings a field, an item or a call gives, tested for equality."""

    def test_equal_and_not(self):
        class Named:
            def __init__(self, name):
                self.name = name

        def count(xs, key):
            a = b = c = d = e = 0
            for t in xs:
                if t.name == "n3":
                    a += 1
                if t.name != key:
                    b += 1
                if key == t.name:
                    c += 1
                if t.name.strip() == "wide \u00e9\u4e00 name of some length":
                    d += 1
                if t.name + "x" != "n3x":
                    e += 1
            return a, b, c, d, e

        long = "wide \u00e9\u4e00 name of some length"
        names = ["n1", "n3", "".join(["n", "3"]), "", " " + long, "n33", "m3"]
        xs = [Named(n) for n in names]
        for _ in range(ROUNDS):
            self.assertEqual(count(xs, "n3"), (2, 5, 2, 1, 5))
        self.assertEqual(count(xs, ""), (2, 6, 1, 1, 5))
        self.assertEqual(count(xs, None), (2, 7, 0, 1, 5))
        before = [sys.getrefcount(t.name) for t in xs]
        for _ in range(ROUNDS):
            count(xs, "m3")
        self.assertEqual([sys.getrefcount(t.name) for t in xs], before)

    def test_other_operands(self):
        class Loud(str):
            def __eq__(self, other):
                return "loud"

            __hash__ = str.__hash__

        class Odd:
            def __eq__(self, other):
                return other == "k"

        def same(d, k):
            return d["k"] == k, d["k"] == "k", "k" != d["k"]

        for _ in range(ROUNDS):
            self.assertEqual(same({"k": "k"}, "k"), (True, True, False))
        self.assertEqual(same({"k": 1}, 1.0), (True, False, True))
        self.assertEqual(same({"k": Loud("k")}, "k")[:2], ("loud", "loud"))
        self.assertEqual(same({"k": Odd()}, "k"), (True, True, False))
        self.assertEqual(same({"k": "k"}, Odd()), (True, True, False))
        self.assertEqual(same({"k": b"k"}, "k"), (False, False, True))


if __name__ == "__main__":
    unittest.main()
