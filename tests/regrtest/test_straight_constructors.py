"""Classes whose __init__ stores its parameters and nothing else."""
import gc
import sys
import unittest
import weakref


class Plain:
    def __init__(self, a, b, c):
        self.a = a
        self.b = b
        self.c = c


class Slotted:
    __slots__ = ("c", "b", "a")

    def __init__(self, a, b, c):
        self.a = a
        self.b = b
        self.c = c


class Swapped:
    def __init__(self, a, b, c):
        self.c = c
        self.a = a
        self.b = b


SHARED = ["shared"]


class Defaulted:
    def __init__(self, a, b=SHARED, c="c"):
        self.b = b
        self.a = a
        self.c = c


KINDS = (Plain, Slotted, Swapped, Defaulted)


class Marker:
    pass


def build(cls, n, value):
    out = None
    for i in range(n):
        out = cls(value, i, "x")
    return out


class StraightConstructors(unittest.TestCase):
    def test_values(self):
        for cls in KINDS:
            for i in range(400):
                o = cls(i, i + 0.5, str(i))
                self.assertEqual((o.a, o.b, o.c), (i, i + 0.5, str(i)))

    def test_attribute_order(self):
        for _ in range(300):
            self.assertEqual(list(vars(Plain(1, 2, 3)).items()),
                             [("a", 1), ("b", 2), ("c", 3)])
            self.assertEqual(list(vars(Swapped(1, 2, 3)).items()),
                             [("c", 3), ("a", 1), ("b", 2)])

    def test_defaults(self):
        before = sys.getrefcount(SHARED)
        for i in range(500):
            o = Defaulted(i)
            self.assertEqual((o.a, o.c), (i, "c"))
            self.assertIs(o.b, SHARED)
            p = Defaulted(i, 7)
            self.assertEqual((p.a, p.b, p.c), (i, 7, "c"))
            q = Defaulted(i, c=9)
            self.assertIs(q.b, SHARED)
            self.assertEqual(q.c, 9)
        del o, p, q
        self.assertEqual(sys.getrefcount(SHARED), before)

    def test_reference_counts(self):
        for cls in KINDS:
            m = Marker()
            before = sys.getrefcount(m)
            kept = [cls(m, i, None) for i in range(300)]
            self.assertEqual(sys.getrefcount(m), before + 300)
            del kept
            self.assertEqual(sys.getrefcount(m), before)
            o = build(cls, 300, m)
            self.assertIs(o.a, m)
            self.assertEqual(sys.getrefcount(m), before + 1)
            del o
            self.assertEqual(sys.getrefcount(m), before)

    def test_same_value_in_every_place(self):
        for cls in KINDS:
            m = Marker()
            before = sys.getrefcount(m)
            for _ in range(300):
                o = cls(m, m, m)
            self.assertEqual(sys.getrefcount(m), before + 3)
            del o
            self.assertEqual(sys.getrefcount(m), before)

    def test_temporaries_live_and_die_with_the_instance(self):
        for cls in KINDS:
            for _ in range(200):
                o = cls(Marker(), [Marker()], {1: Marker()})
                refs = [weakref.ref(o.a), weakref.ref(o.b[0]), weakref.ref(o.c[1])]
                self.assertTrue(all(r() is not None for r in refs))
                del o
                self.assertTrue(all(r() is None for r in refs))

    def test_wrong_calls(self):
        for cls in KINDS:
            build(cls, 300, 1)
            for args in ((), (1, 2, 3, 4)):
                with self.assertRaises(TypeError):
                    cls(*args)
            with self.assertRaises(TypeError):
                cls(1, 2, 3, d=4)
        m = Marker()
        before = sys.getrefcount(m)
        for _ in range(100):
            try:
                Plain(m, m)
            except TypeError:
                pass
        self.assertEqual(sys.getrefcount(m), before)

    def test_cycles_are_collected(self):
        class Node:
            def __init__(self, up, items):
                self.up = up
                self.items = items

        def ring(n):
            refs = []
            for _ in range(n):
                items = []
                node = Node(None, items)
                other = Node(node, items)
                items.append(other)
                node.up = other
                refs.append(weakref.ref(node))
            return refs

        refs = ring(500)
        gc.collect()
        self.assertEqual([r for r in refs if r() is not None], [])

    def test_a_first_field_holding_a_cycle(self):
        class Holder:
            def __init__(self, a, b):
                self.a = a
                self.b = b

        refs = []
        for _ in range(300):
            box = [None]
            h = Holder(1, box)
            box[0] = h
            refs.append(weakref.ref(h))
        del h, box
        gc.collect()
        self.assertEqual([r for r in refs if r() is not None], [])

    def test_the_class_changes(self):
        class Point:
            def __init__(self, x, y):
                self.x = x
                self.y = y

        def make(n):
            for i in range(n):
                p = Point(i, -i)
            return p

        self.assertEqual(vars(make(400)), {"x": 399, "y": -399})
        seen = []

        class Watch:
            def __set__(self, obj, value):
                seen.append(value)

            def __get__(self, obj, cls=None):
                return "watched"

        Point.y = Watch()
        p = make(3)
        self.assertEqual((p.x, p.y), (2, "watched"))
        self.assertEqual(seen, [0, -1, -2])
        del Point.y
        self.assertEqual(vars(make(400)), {"x": 399, "y": -399})

        def init(self, x, y):
            self.x = y
            self.y = x

        Point.__init__ = init
        self.assertEqual(vars(make(400)), {"x": -399, "y": 399})
        Point.__setattr__ = lambda self, k, v: object.__setattr__(self, k, (v,))
        self.assertEqual(vars(make(3)), {"x": (-2,), "y": (2,)})

    def test_defaults_change(self):
        class D:
            def __init__(self, a, b=1):
                self.a = a
                self.b = b

        def make(n):
            for i in range(n):
                d = D(i)
            return d.b

        self.assertEqual(make(400), 1)
        D.__init__.__defaults__ = (2,)
        self.assertEqual(make(400), 2)
        D.__init__.__defaults__ = None
        with self.assertRaises(TypeError):
            make(1)

    def test_a_finalizer(self):
        log = []

        class F:
            def __init__(self, n, tag):
                self.n = n
                self.tag = tag

            def __del__(self):
                log.append(self.n)

        for i in range(300):
            F(i, None)
        self.assertEqual(log, list(range(300)))

    def test_subclasses(self):
        class Sub(Plain):
            extra = 1

        class SlottedSub(Slotted):
            pass

        for i in range(400):
            s = Sub(i, 2, 3)
            t = SlottedSub(i, 2, 3)
            t.more = i
            self.assertEqual((s.a, s.b, s.c, s.extra), (i, 2, 3, 1))
            self.assertEqual((t.a, t.b, t.c, t.more), (i, 2, 3, i))
            self.assertEqual(vars(t), {"more": i})

    def test_a_dict_that_was_looked_at(self):
        # Its storage may be used again for the next instance.
        for i in range(400):
            p = Plain(i, [i], None)
            d = p.__dict__
            self.assertEqual(d, {"a": i, "b": [i], "c": None})
            d["z"] = 1
            self.assertEqual(p.z, 1)
            del p, d
            self.assertEqual(vars(Plain(1, 2, 3)), {"a": 1, "b": 2, "c": 3})

    def test_recursion_limit(self):
        def down(n):
            Plain(n, n, n)
            return down(n + 1)

        with self.assertRaises(RecursionError):
            down(0)
        self.assertEqual(Plain(1, 2, 3).c, 3)


if __name__ == "__main__":
    unittest.main()
