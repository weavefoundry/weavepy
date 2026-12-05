"""Containers stored into fresh instances by compiled constructors.

A framed `__init__` entered from compiled code finds room for its class's
names and appends its stores in line; a store of a container into an
instance the collector doesn't track yet tracks it first. Cycles made
through such stores must be collected, `gc.is_tracked` must agree with
CPython, and attribute order and values must be the usual ones.
"""

import gc
import unittest
import weakref


class Node:
    def __init__(self, value, parent=None):
        self.value = value
        self.children = []
        self.parent = parent
        if parent is not None:
            parent.children.append(self)


class Holder:
    def __init__(self, x):
        self.x = x
        self.items = [x]
        self.meta = {"x": x}


class Pair:
    def __init__(self, a, b):
        self.a = a
        self.b = b


class Named:
    __slots__ = ("name", "big", "ref", "__weakref__")

    def __init__(self, i):
        self.name = "n%d" % i
        self.big = (1 << 80) + i


class NamedDict:
    def __init__(self, i):
        self.name = "n%d" % i
        self.big = (1 << 80) + i
        self.z = complex(i, 1)
        self.ref = None


class CtorContainerStoreTests(unittest.TestCase):
    def test_values_and_order(self):
        for i in range(5000):
            h = Holder(i)
            self.assertEqual(list(vars(h)), ["x", "items", "meta"])
            self.assertEqual((h.x, h.items, h.meta), (i, [i], {"x": i}))

    def test_tracked_like_cpython(self):
        for i in range(5000):
            h = Holder(i)
            self.assertTrue(gc.is_tracked(h))
        for i in range(5000):
            p = Pair(i, [i])
            self.assertTrue(gc.is_tracked(p))

    def test_cycles_collected(self):
        refs = []
        for i in range(5000):
            root = Node(i)
            Node(i + 1, root)
            refs.append(weakref.ref(root))
            del root
        gc.collect()
        self.assertEqual(sum(r() is not None for r in refs), 0)

    def test_self_cycle_via_container(self):
        refs = []
        for i in range(5000):
            h = Holder(i)
            h.items.append(h)
            refs.append(weakref.ref(h))
            del h
        gc.collect()
        self.assertEqual(sum(r() is not None for r in refs), 0)

    def test_atomic_stores_then_cycles(self):
        # Strings, big ints and complex numbers leave a fresh instance
        # untracked; a later container that closes a cycle still gets it
        # collected.
        for cls in (Named, NamedDict):
            refs = []
            for i in range(5000):
                o = cls(i)
                self.assertEqual((o.name, o.big), ("n%d" % i, (1 << 80) + i))
                if i % 2:
                    o.ref = [o]
                refs.append(weakref.ref(o))
                del o
            gc.collect()
            self.assertEqual(sum(r() is not None for r in refs), 0)
            self.assertTrue(gc.is_tracked(cls(1)))

    def test_shared_containers(self):
        shared = []
        made = []
        for i in range(5000):
            p = Pair(shared, i)
            made.append(p)
        self.assertTrue(all(p.a is shared for p in made))
        shared.append(1)
        self.assertEqual(made[-1].a, [1])


if __name__ == "__main__":
    unittest.main()
