"""Calls whose results a loop discards (`f(x)` as a statement), mixed with
calls whose results it keeps, in loops long enough for every tier to
compile them, and constructors whose `__init__` only passes."""

import gc
import unittest
import weakref

N = 30000


class P:
    def __init__(self, a, b):
        self.a = a
        self.b = b


class Shared:
    pass


SHARED = Shared()


def same():
    return SHARED


def fresh(i):
    return P(i, -i)


class Empty:
    def __init__(self, a, b):
        pass


class EmptySlots:
    __slots__ = ("a",)

    def __init__(self, a, b):
        pass


class NoSlots:
    __slots__ = ()

    def __init__(self):
        pass


class Bare:
    pass


class Dying:
    def __init__(self, log, i):
        self.log = log
        self.i = i

    def __del__(self):
        self.log.append(self.i)


class DiscardedCallResults(unittest.TestCase):
    def test_kept_results_survive_discarded_neighbors(self):
        def run(n):
            out = []
            for i in range(n):
                P(i, 2)
                p = P(i, 3)
                fresh(i)
                q = fresh(i + 1)
                P(i, 4)
                out.append((p, q))
            return out

        out = run(N)
        self.assertEqual(len(out), N)
        for i, (p, q) in enumerate(out):
            self.assertEqual((p.a, p.b), (i, 3))
            self.assertEqual((q.a, q.b), (i + 1, -(i + 1)))
            self.assertIsNot(p, q)
        self.assertEqual(len({id(p) for p, _ in out}), N)

    def test_same_object_kept_then_discarded(self):
        def run(n):
            keep = None
            total = 0
            for i in range(n):
                keep = same()
                same()
                keep.x = i
                total += keep.x
            return keep, total

        keep, total = run(N)
        self.assertIs(keep, SHARED)
        self.assertEqual(SHARED.x, N - 1)
        self.assertEqual(total, N * (N - 1) // 2)

    def test_discarded_instance_with_weak_reference(self):
        refs = []

        def make(i):
            p = P(i, i)
            refs.append(weakref.ref(p))
            return p

        def run(n):
            for i in range(n):
                make(i)

        run(N)
        gc.collect()
        self.assertEqual(len(refs), N)
        self.assertTrue(all(r() is None for r in refs))

    def test_discarded_instances_with_finalizers_die_in_order(self):
        log = []

        def run(n):
            for i in range(n):
                Dying(log, i)

        run(N)
        self.assertEqual(log, list(range(N)))

    def test_discarded_results_can_be_reused_storage(self):
        def run(n):
            kept = []
            for i in range(n):
                P(i, "x")
                if i % 1000 == 0:
                    kept.append(P(i, "y"))
            return kept

        kept = run(N)
        self.assertEqual([(p.a, p.b) for p in kept], [(i, "y") for i in range(0, N, 1000)])


class PassOnlyInit(unittest.TestCase):
    def test_pass_init_sets_nothing(self):
        def run(n):
            last = None
            for i in range(n):
                Empty(i, 2)
                last = Empty(i, 3)
            return last

        e = run(N)
        self.assertEqual(vars(e), {})
        self.assertFalse(hasattr(e, "a"))
        e.a = 1
        self.assertEqual(vars(e), {"a": 1})

    def test_pass_init_leaves_slots_unset(self):
        def run(n):
            last = None
            for i in range(n):
                EmptySlots(i, 2)
                last = EmptySlots(i, 3)
            return last

        e = run(N)
        with self.assertRaises(AttributeError):
            e.a
        e.a = 5
        self.assertEqual(e.a, 5)
        self.assertFalse(hasattr(e, "__dict__"))

    def test_pass_init_without_parameters(self):
        def run(n):
            made = []
            for i in range(n):
                NoSlots()
                Bare()
                if i % 5000 == 0:
                    made.append((NoSlots(), Bare()))
            return made

        made = run(N)
        self.assertEqual(len(made), N // 5000)
        for a, b in made:
            self.assertIs(type(a), NoSlots)
            self.assertIs(type(b), Bare)
            self.assertEqual(vars(b), {})

    def test_pass_init_still_checks_arguments(self):
        def run(n, extra):
            for i in range(n):
                if i == n - 1 and extra:
                    Empty(i, 2, 3)
                else:
                    Empty(i, 2)

        run(N, False)
        with self.assertRaises(TypeError):
            run(N, True)
        with self.assertRaises(TypeError):
            Empty(1)


if __name__ == "__main__":
    unittest.main()
