"""Discarded instances that hold containers (`self.items = []`).

Such an instance is tracked by the collector from its first container
store. When a loop discards it, it can still go back to the instance pool,
so the next instance built must carry nothing of it, the values it held
must be released at once (their finalizers run at the statement), and the
collector must not see it again.
"""

import gc
import unittest
import weakref


class Holder:
    def __init__(self, a):
        self.a = a
        self.items = []


class Slotted:
    __slots__ = ("a", "items")

    def __init__(self, a):
        self.a = a
        self.items = [a]


class Other:
    def __init__(self, b):
        self.b = b


class Noisy:
    def __init__(self, log, tag):
        self.log = log
        self.tag = tag

    def __del__(self):
        self.log.append(self.tag)


class Carrier:
    def __init__(self, log, tag):
        self.items = [Noisy(log, tag)]


class Nest:
    def __init__(self, log, tag):
        self.inner = Carrier(log, tag)
        self.more = {}


class Target:
    pass


class Pointer:
    def __init__(self, t):
        self.items = [t]


class Cyclic:
    def __init__(self):
        self.items = [self]


class Box:
    def __init__(self, t):
        self.items = [t]


class PooledContainerHolderTests(unittest.TestCase):
    def test_no_state_carries_over(self):
        for i in range(3000):
            Holder(i)
            Slotted(i)
        o = Other(1)
        self.assertEqual(vars(o), {"b": 1})
        h = Holder(5)
        self.assertEqual(vars(h), {"a": 5, "items": []})
        s = Slotted(7)
        self.assertEqual((s.a, s.items), (7, [7]))

    def test_values_finalized_at_the_statement(self):
        log = []

        def run():
            for i in range(2000):
                Carrier(log, i)
                if len(log) != i + 1:
                    return i
            return None

        self.assertIsNone(run())
        self.assertEqual(log, list(range(2000)))

    def test_nested_holders_release_at_the_statement(self):
        log = []

        def run():
            for i in range(2000):
                Nest(log, i)
                if len(log) != i + 1:
                    return i
            return None

        self.assertIsNone(run())

    def test_held_values_die_with_the_holder(self):
        refs = []

        def run():
            for i in range(2000):
                t = Target()
                refs.append(weakref.ref(t))
                Pointer(t)
                del t

        run()
        self.assertTrue(all(r() is None for r in refs))

    def test_kept_holder_keeps_its_values(self):
        kept = []

        def run():
            for i in range(2000):
                h = Holder(i)
                h.items.append(i)
                if i % 100 == 0:
                    kept.append(h)
                Holder(-i)

        run()
        self.assertEqual([(h.a, h.items) for h in kept], [(i, [i]) for i in range(0, 2000, 100)])

    def test_cycles_still_collected(self):
        def run():
            for i in range(2000):
                Cyclic()

        run()
        gc.collect()
        self.assertEqual([o for o in gc.get_objects() if type(o) is Cyclic], [])

    def test_collector_does_not_see_pooled_instances(self):
        def run():
            for i in range(2000):
                Box(i)

        run()
        gc.collect()
        self.assertEqual([o for o in gc.get_objects() if type(o) is Box], [])
        b = Box(3)
        self.assertTrue(gc.is_tracked(b))
        self.assertEqual(b.items, [3])

    def test_published_dict_holders(self):
        # A holder whose `__dict__` was read (as `logging.Formatter` reads
        # a record's): a dict someone keeps still shows its holder's
        # values, and each new holder's dict holds only its own.
        kept = []
        for i in range(3000):
            h = Holder(i)
            d = h.__dict__
            self.assertEqual(d, {"a": i, "items": []})
            if i % 500 == 0:
                kept.append((i, d))
            h.extra = i
            self.assertEqual(set(vars(h)), {"a", "items", "extra"})
        for i, d in kept:
            self.assertEqual(d, {"a": i, "items": [], "extra": i})


if __name__ == "__main__":
    unittest.main()
