"""`C(...).field` of a fresh instance, the read releasing its last reference.

The frame JIT's field cache answers the read, then the instance goes. The
value must outlive the instance, the instance's finalizer and weak
reference callbacks must run at the read, before the next statement, and
a slotted class or a field shadowed later must read as the general path
reads it.
"""

import gc
import unittest
import weakref


class Plain:
    def __init__(self, a):
        self.a = a + 1
        self.b = [a]


class Logged:
    def __init__(self, a, log):
        self.a = a
        self.log = log

    def __del__(self):
        self.log.append("del")


class Slotted:
    __slots__ = ("a", "b")

    def __init__(self, a):
        self.a = a
        self.b = [a]


class FreshReceiverFieldRead(unittest.TestCase):
    def test_value_outlives_instance(self):
        t = 0
        kept = []
        for i in range(3000):
            t += Plain(i).a
            kept.append(Plain(i).b)
        self.assertEqual(t, sum(range(1, 3001)))
        self.assertEqual(kept[-1], [2999])
        self.assertEqual(len(kept), 3000)

    def test_finalizer_runs_at_the_read(self):
        log = []
        for i in range(3000):
            log.append(Logged(i, log).a)
        self.assertEqual(log[:4], ["del", 0, "del", 1])
        self.assertEqual(log[-2:], ["del", 2999])
        self.assertEqual(len(log), 6000)

    def test_finalizer_runs_at_a_polymorphic_read(self):
        class L2(Logged):
            pass

        class L3(Logged):
            pass

        class L4(Logged):
            pass

        kinds = (Logged, L2, L3, L4)
        log = []
        for i in range(3000):
            log.append(kinds[i % 4](i, log).a)
        self.assertEqual(log[0::2], ["del"] * 3000)
        self.assertEqual(log[1::2], list(range(3000)))

    def test_weakref_callback_runs_at_the_read(self):
        log = []

        def make(i):
            p = Plain(i)
            refs.append(weakref.ref(p, lambda r: log.append("gone")))
            return p

        refs = []
        for i in range(2000):
            log.append(make(i).a)
            refs.clear()
        self.assertEqual(log[:4], ["gone", 1, "gone", 2])
        self.assertEqual(len(log), 4000)

    def test_slotted(self):
        t = 0
        for i in range(3000):
            t += Slotted(i).a + len(Slotted(i).b)
        self.assertEqual(t, sum(range(3000)) + 3000)

    def test_shadowed_mid_loop(self):
        class K:
            def __init__(self, a):
                self.a = a

        out = []
        for i in range(3000):
            if i == 1500:
                K.a = property(lambda self: -1, lambda self, v: None)
            out.append(K(i).a)
        self.assertEqual(out[1499], 1499)
        self.assertEqual(out[1500:], [-1] * 1500)

    def test_cycle_kept_until_collection(self):
        class Cyc:
            def __init__(self, a):
                self.a = a
                self.me = self

        gc.collect()
        refs = []
        t = 0
        for i in range(2000):
            c = Cyc(i)
            refs.append(weakref.ref(c))
            del c
            t += Cyc(i).a
        self.assertEqual(t, sum(range(2000)))
        gc.collect()
        self.assertTrue(all(r() is None for r in refs))


if __name__ == "__main__":
    unittest.main()
