"""Weak references as set and dict keys compare as their referents do: a
`WeakSet` adds, finds and discards members through fresh references, two
references to equal referents with their own `__eq__` still ask it, and
a dead reference equals only itself."""

import gc
import unittest
import weakref

N = 2000


class Plain:
    pass


class Valued:
    calls = 0

    def __init__(self, v):
        self.v = v

    def __eq__(self, other):
        Valued.calls += 1
        return isinstance(other, Valued) and self.v == other.v

    def __hash__(self):
        return hash(self.v)


class WeakKeyTests(unittest.TestCase):
    def test_weakset_add_discard(self):
        objs = [Plain() for _ in range(16)]
        w = weakref.WeakSet()
        for i in range(N):
            o = objs[i & 15]
            w.add(o)
            self.assertIn(o, w)
            w.discard(o)
            self.assertNotIn(o, w)
        self.assertEqual(len(w), 0)
        for o in objs:
            w.add(o)
        self.assertEqual(len(w), 16)
        for o in objs[:8]:
            w.discard(o)
        self.assertEqual(set(w), set(objs[8:]))

    def test_weakset_remove_and_discard_edges(self):
        objs = [Plain() for _ in range(8)]
        w = weakref.WeakSet(objs)
        for _ in range(N // 10):
            w.discard(Plain())
            w.discard(objs[0])
            w.add(objs[0])
        w.remove(objs[1])
        self.assertNotIn(objs[1], w)
        with self.assertRaises(KeyError):
            w.remove(objs[1])
        with self.assertRaises(TypeError):
            w.discard(1)
        with self.assertRaises(TypeError):
            w.remove("x")

        class Slotted:
            __slots__ = ("a",)

        with self.assertRaises(TypeError):
            w.discard(Slotted())
        v = Valued(3)
        w.add(v)
        w.discard(Valued(3))
        self.assertNotIn(v, w)
        self.assertEqual(len(w), 7)
        it = iter(w)
        next(it)
        w.discard(objs[2])
        self.assertEqual(len(w), 6)

    def test_distinct_plain_referents(self):
        a, b = Plain(), Plain()
        s = {weakref.ref(a)}
        for _ in range(N // 10):
            self.assertIn(weakref.ref(a), s)
            self.assertNotIn(weakref.ref(b), s)

    def test_referents_with_own_eq(self):
        a, b, c = Valued(1), Valued(1), Valued(2)
        s = set()
        ra = weakref.ref(a, lambda r: None)
        s.add(ra)
        Valued.calls = 0
        for _ in range(N // 10):
            self.assertIn(weakref.ref(b), s)
            self.assertNotIn(weakref.ref(c), s)
        self.assertGreater(Valued.calls, 0)
        self.assertEqual(weakref.ref(a), weakref.ref(b))
        self.assertNotEqual(weakref.ref(a), weakref.ref(c))

    def test_same_referent_still_asks_eq(self):
        a = Valued(7)
        s = {weakref.ref(a, lambda r: None)}
        Valued.calls = 0
        for _ in range(N // 10):
            self.assertIn(weakref.ref(a), s)
        self.assertEqual(Valued.calls, N // 10)

    def test_native_referents(self):
        a = frozenset([1, 2])
        b = frozenset([2, 1])

        class K(frozenset):
            pass

        ka, kb = K([1]), K([1])
        s = {weakref.ref(ka)}
        for _ in range(N // 10):
            self.assertIn(weakref.ref(kb), s)
        del a, b

    def test_dead_reference(self):
        o = Plain()
        r = weakref.ref(o)
        h = hash(r)
        s = {r}
        del o
        gc.collect()
        self.assertIsNone(r())
        self.assertIn(r, s)
        p = Plain()
        rp = weakref.ref(p)
        self.assertNotEqual(r, rp)
        self.assertEqual(hash(r), h)

    def test_weak_key_and_value_dicts(self):
        objs = [Valued(i) for i in range(32)]
        d = weakref.WeakKeyDictionary()
        for i in range(N // 4):
            d[objs[i & 31]] = i
            self.assertEqual(d[Valued(i & 31)], i)
        v = weakref.WeakValueDictionary()
        for i, o in enumerate(objs):
            v[i] = o
        self.assertIs(v[5], objs[5])
        self.assertEqual(len(v), 32)

    def test_subclass_refs_untouched(self):
        class R(weakref.ref):
            def __eq__(self, other):
                return True

            __hash__ = weakref.ref.__hash__

        a, b = Plain(), Plain()
        s = {R(a)}
        self.assertIn(weakref.ref(a), s)
        self.assertEqual(R(a), weakref.ref(b))


if __name__ == "__main__":
    unittest.main()
