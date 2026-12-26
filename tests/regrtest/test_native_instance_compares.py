"""heapq, bisect and list membership over instances whose comparison
methods are simple enough to be evaluated in place."""

import bisect
import heapq
import unittest


class P:
    __slots__ = ("x", "y")

    def __init__(self, x, y):
        self.x = x
        self.y = y

    def __lt__(self, o):
        return self.x < o.x

    def __eq__(self, o):
        return self.x == o.x and self.y == o.y

    __hash__ = None


class D:
    def __init__(self, v):
        self.v = v

    def __lt__(self, o):
        return self.v < o.v

    def __eq__(self, o):
        return self.v == o.v

    __hash__ = None


class Rev(D):
    def __gt__(self, o):
        return self.v < o.v


class NotImpl:
    def __init__(self, v):
        self.v = v

    def __lt__(self, o):
        if isinstance(o, NotImpl):
            return NotImplemented
        return self.v < o.v


class Odd:
    def __init__(self, v):
        self.v = v

    def __lt__(self, o):
        return self.v - o.v


class Loud:
    calls = 0

    def __init__(self, v):
        self.v = v

    def __lt__(self, o):
        Loud.calls += 1
        return self.v < o.v


def values(seq):
    return [o.x if isinstance(o, P) else o.v for o in seq]


class HeapTest(unittest.TestCase):
    def test_heapify_and_pop(self):
        data = [(i * 37) % 101 for i in range(60)]
        for _ in range(50):
            h = [P(v, i) for i, v in enumerate(data)]
            heapq.heapify(h)
            out = [heapq.heappop(h).x for _ in range(len(data))]
            self.assertEqual(out, sorted(data))

    def test_dict_instances(self):
        data = [(i * 13) % 31 for i in range(40)]
        for _ in range(50):
            h = []
            for v in data:
                heapq.heappush(h, D(v))
            self.assertEqual(values(heapq.nsmallest(5, h)), sorted(data)[:5])
            self.assertEqual(heapq.heappop(h).v, min(data))

    def test_subclass_reflected(self):
        # A subclass's reflected __gt__ is tried first when it overrides it.
        for _ in range(50):
            h = [D(3), Rev(1), D(2), Rev(5)]
            heapq.heapify(h)
            self.assertEqual(sorted(values(h)), [1, 2, 3, 5])

    def test_not_implemented_raises(self):
        for _ in range(50):
            h = [NotImpl(2), NotImpl(1)]
            with self.assertRaises(TypeError):
                heapq.heapify(h)

    def test_non_bool_result(self):
        for _ in range(50):
            h = [Odd(3), Odd(1), Odd(2)]
            heapq.heapify(h)
            self.assertEqual(len(h), 3)

    def test_side_effects_run(self):
        Loud.calls = 0
        for _ in range(50):
            h = [Loud(i) for i in range(10, 0, -1)]
            heapq.heapify(h)
        self.assertGreater(Loud.calls, 0)

    def test_raising_lt(self):
        class Bad(D):
            def __lt__(self, o):
                return self.missing < o.v

        for _ in range(50):
            with self.assertRaises(AttributeError):
                heapq.heapify([Bad(2), Bad(1)])


class BisectTest(unittest.TestCase):
    def test_bisect_instances(self):
        xs = [D(v) for v in range(0, 40, 2)]
        for _ in range(100):
            self.assertEqual(bisect.bisect_left(xs, D(10)), 5)
            self.assertEqual(bisect.bisect_right(xs, D(10)), 6)
            self.assertEqual(bisect.bisect(xs, D(11)), 6)

    def test_insort_slotted(self):
        for _ in range(50):
            xs = []
            for i, v in enumerate([5, 1, 4, 1, 3]):
                bisect.insort(xs, P(v, i))
            self.assertEqual(values(xs), [1, 1, 3, 4, 5])
            self.assertEqual([p.y for p in xs], [1, 3, 4, 2, 0])

    def test_not_implemented(self):
        xs = [NotImpl(1), NotImpl(3)]
        for _ in range(50):
            with self.assertRaises(TypeError):
                bisect.bisect(xs, NotImpl(2))


class MembershipTest(unittest.TestCase):
    def test_index_count_in(self):
        ps = [P(i % 5, i) for i in range(20)]
        for _ in range(100):
            self.assertEqual(ps.index(P(3, 13)), 13)
            self.assertEqual(ps.count(P(2, 7)), 1)
            self.assertIn(P(4, 9), ps)
            self.assertNotIn(P(4, 10), ps)
            self.assertEqual([D(1), D(2)].index(D(2)), 1)

    def test_remove(self):
        for _ in range(50):
            ds = [D(i) for i in range(6)]
            ds.remove(D(3))
            self.assertEqual(values(ds), [0, 1, 2, 4, 5])
            with self.assertRaises(ValueError):
                ds.remove(D(3))

    def test_eq_not_bool(self):
        class E:
            def __init__(self, v):
                self.v = v

            def __eq__(self, o):
                return self.v - o.v == 0 and "yes"

            __hash__ = None

        for _ in range(50):
            self.assertEqual([E(1), E(2)].index(E(2)), 1)
            self.assertIn(E(1), [E(1)])


class Rec:
    log = []

    def __init__(self, v):
        self.v = v

    def __eq__(self, o):
        Rec.log.append("eq")
        return self.v == o.v

    def __lt__(self, o):
        Rec.log.append("lt")
        return "yes" if self.v < o.v else ""

    __hash__ = None


class Never:
    def __eq__(self, o):
        return False

    __hash__ = None


class TupleItemsTest(unittest.TestCase):
    def test_eq_runs_whatever_the_lengths(self):
        for _ in range(100):
            Rec.log.clear()
            self.assertFalse((Rec(1),) == (Rec(1), 2))
            self.assertEqual(Rec.log, ["eq"])
            Rec.log.clear()
            self.assertTrue((Rec(1), 2) != (Rec(1),))
            self.assertEqual(Rec.log, ["eq"])

    def test_deciding_pair_result_is_raw(self):
        for _ in range(100):
            self.assertEqual((Rec(1), 0) < (Rec(2), 0), "yes")
            self.assertEqual((Rec(3),) < (Rec(2),), "")
            self.assertIs((Rec(1), 0) < (Rec(1), 1), True)
            self.assertIs((Rec(1), 0) < (Rec(1),), False)

    def test_identity_counts_as_equal(self):
        n = Never()
        for _ in range(100):
            self.assertTrue((n, 1) == (n, 1))
            self.assertFalse((n, 1) == (Never(), 1))
            self.assertTrue((n, 1) < (n, 2))
            nan = float("nan")
            self.assertTrue((nan,) == (nan,))
            self.assertFalse((nan,) == (float("nan"),))

    def test_nested_and_mixed(self):
        a = ((D(1), "x"), D(2))
        b = ((D(1), "x"), D(3))
        for _ in range(100):
            self.assertTrue(a < b)
            self.assertFalse(a == b)
            self.assertTrue(a <= ((D(1), "x"), D(2)))
            with self.assertRaises(TypeError):
                (D(1), 1) < (D(1), "a")

    def test_errors_propagate(self):
        class Boom:
            def __eq__(self, o):
                raise ValueError("boom")

            __hash__ = None

        for _ in range(50):
            with self.assertRaises(ValueError):
                (Boom(), 1) < (Boom(), 2)
            with self.assertRaises(ValueError):
                (Boom(),) in [(Boom(),)]

    def test_algorithms_over_pairs(self):
        ps = [(D(i % 7), i) for i in range(30)]
        for _ in range(50):
            self.assertEqual(min(ps)[1], 0)
            self.assertEqual(max(ps)[1], 27)
            self.assertIn((D(3), 10), ps)
            self.assertEqual(ps.index((D(4), 11)), 11)
            self.assertEqual([t[1] for t in heapq.nsmallest(3, ps)], [0, 7, 14])
            self.assertEqual([t[1] for t in sorted(ps)][:3], [0, 7, 14])

    def test_reflected_and_not_implemented(self):
        for _ in range(50):
            # (The subclass overrides the reflected method, which runs first.)
            self.assertFalse((D(1), 0) < (Rev(2), 0))
            with self.assertRaises(TypeError):
                (NotImpl(1),) < (NotImpl(2),)


class OnlyLt:
    __slots__ = ("v", "tag")

    def __init__(self, v, tag=None):
        self.v = v
        self.tag = tag

    def __lt__(self, o):
        return self.v < o.v


class MinMaxTest(unittest.TestCase):
    def test_two_arguments(self):
        for i in range(300):
            a, b = OnlyLt(i % 7, "a"), OnlyLt(3, "b")
            self.assertIs(min(a, b), a if a.v <= 3 else b)
            self.assertIs(max(a, b), a if a.v >= 3 else b)
            # (Equal ones: the first wins.)
            c, d = OnlyLt(1, "c"), OnlyLt(1, "d")
            self.assertEqual((min(c, d).tag, max(c, d).tag), ("c", "c"))

    def test_lists(self):
        objs = [OnlyLt(v, i) for i, v in enumerate([5, 2, 9, 2, 9, 0, 0])]
        for _ in range(300):
            self.assertEqual(min(objs).tag, 5)
            self.assertEqual(max(objs).tag, 2)
            self.assertEqual(max(*objs).tag, 2)
            self.assertEqual(min(tuple(objs)).tag, 5)

    def test_reflected_and_mixed(self):
        for _ in range(300):
            self.assertEqual(max(D(1), Rev(2)).v, 1)
            self.assertEqual(min(D(1), D(2)).v, 1)
            with self.assertRaises(TypeError):
                max(NotImpl(1), NotImpl(2))
            with self.assertRaises(TypeError):
                min(OnlyLt(1), 5)

    def test_effects_and_errors(self):
        log = []

        class Loud:
            def __init__(self, v):
                self.v = v

            def __lt__(self, o):
                log.append((self.v, o.v))
                return self.v < o.v

        class Raises:
            def __lt__(self, o):
                raise KeyError("lt")

        for _ in range(100):
            log.clear()
            self.assertEqual(min(Loud(3), Loud(1), Loud(2)).v, 1)
            self.assertEqual(log, [(1, 3), (2, 1)])
            with self.assertRaises(KeyError):
                min(Raises(), Raises())
        with self.assertRaises(ValueError):
            min([])


if __name__ == "__main__":
    unittest.main()
