"""types.SimpleNamespace objects holding only scalars until later
stores make cycles (the collector must still find them), gc.is_tracked,
gc.get_objects and gc.get_referrers on them; and attribute reads
straight off a call's fresh result (P(i).a), whose receiver the read
releases for the last time: plain and slotted classes, a class with
__del__, a weak reference's callback, a property, a class attribute
and a missing slot, in warm loops."""

import gc
import types
import unittest
import weakref


class Plain:
    def __init__(self, a, b):
        self.a = a
        self.b = b


class Slotted:
    __slots__ = ("a", "b")

    def __init__(self, a, b):
        self.a = a
        self.b = b


class Partial:
    __slots__ = ("a", "b")

    def __init__(self, a):
        self.a = a


class Dying:
    log = []

    def __init__(self, a):
        self.a = a

    def __del__(self):
        Dying.log.append(self.a)


class WithProp:
    k = 7

    def __init__(self, v):
        self._v = v

    @property
    def v(self):
        return self._v * 2


class NamespaceGcTest(unittest.TestCase):
    def test_cycle_made_after_construction(self):
        Dying.log.clear()
        for i in range(200):
            ns = types.SimpleNamespace(a=i, b="x")
            ns.d = Dying(i)
            ns.me = ns
            del ns
        gc.collect()
        self.assertEqual(sorted(Dying.log), list(range(200)))

    def test_cycle_through_instance(self):
        Dying.log.clear()
        for i in range(200):
            ns = types.SimpleNamespace(n=i)
            o = Dying(i)
            o.ns = ns
            ns.o = o
            del ns, o
        gc.collect()
        self.assertEqual(len(Dying.log), 200)

    def test_is_tracked_and_get_objects(self):
        for i in range(100):
            ns = types.SimpleNamespace(a=i)
            self.assertTrue(gc.is_tracked(ns))
        ns = types.SimpleNamespace(z=1)
        self.assertTrue(any(o is ns for o in gc.get_objects()))
        holder = types.SimpleNamespace(child=[1, 2])
        refs = gc.get_referrers(holder.child)
        self.assertTrue(any(r is holder or r is holder.__dict__ for r in refs))

    def test_empty_and_reads(self):
        total = 0
        for i in range(2000):
            total += types.SimpleNamespace(a=i).a
            e = types.SimpleNamespace()
            e.x = i
            total -= e.x
        self.assertEqual(total, 0)


class FreshReceiverReadsTest(unittest.TestCase):
    def test_fields(self):
        total = 0
        for i in range(2000):
            total += Plain(i, 1).a + Slotted(i, 2).b
        self.assertEqual(total, sum(range(2000)) + 2 * 2000)

    def test_finalizer_runs_before_next_statement(self):
        Dying.log.clear()
        for i in range(1000):
            x = Dying(i).a
            self.assertEqual(Dying.log[-1], i)
            self.assertEqual(x, i)
        self.assertEqual(len(Dying.log), 1000)

    def test_weakref_callback(self):
        seen = []
        refs = []

        def make(i):
            p = Plain(i, 0)
            refs.append(weakref.ref(p, lambda r, i=i: seen.append(i)))
            return p

        for i in range(500):
            self.assertEqual(make(i).a, i)
            self.assertEqual(seen[-1], i)
        refs.clear()

    def test_property_and_class_attribute(self):
        for i in range(1000):
            self.assertEqual(WithProp(i).v, 2 * i)
            self.assertEqual(WithProp(i).k, 7)

    def test_unset_slot(self):
        for i in range(500):
            self.assertEqual(Partial(i).a, i)
            with self.assertRaises(AttributeError):
                Partial(i).b

    def test_shared_receiver(self):
        keep = []
        for i in range(500):
            p = Slotted(i, i)
            keep.append(p)
            self.assertEqual(keep[-1].a, i)
        gc.collect()
        self.assertEqual(sum(p.b for p in keep), sum(range(500)))


if __name__ == "__main__":
    unittest.main()
