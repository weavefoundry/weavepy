"""Store-only constructors built by compiled code's class dispatch.

A class whose `__init__` only stores its parameters and constants is
stamped at its version once compiled code builds one, and later calls
build the instance from the class's slot. Changes to the class, its
`__init__` or its code, unused and last-reference arguments, defaults and
finalizers must all behave as CPython's calls do.
"""

import gc
import unittest


class Point:
    def __init__(self, x, y=0):
        self.x = x
        self.y = y


class Tagged:
    def __init__(self, value, unused):
        self.value = value
        self.kind = "tagged"


class Tracked:
    freed = 0

    def __del__(self):
        Tracked.freed += 1


class Mutable:
    def __init__(self, a):
        self.a = a


class Meta(type):
    calls = 0

    def __call__(cls, *args, **kwargs):
        Meta.calls += 1
        return super().__call__(*args, **kwargs)


class Plain:
    def __init__(self, a):
        self.a = a


class StoreCtorEntryTests(unittest.TestCase):
    def test_values_and_defaults(self):
        for i in range(3000):
            p = Point(i)
            self.assertEqual((p.x, p.y), (i, 0))
            q = Point(i, -i)
            self.assertEqual(vars(q), {"x": i, "y": -i})

    def test_heap_arguments(self):
        for i in range(3000):
            items = [i]
            p = Point(items, items)
            self.assertIs(p.x, items)
            self.assertIs(p.y, items)
        for i in range(3000):
            p = Point([i])
            self.assertEqual(p.x, [i])

    def test_unused_last_reference_released(self):
        Tracked.freed = 0
        for i in range(3000):
            t = Tagged(i, Tracked())
            self.assertEqual((t.value, t.kind), (i, "tagged"))
        gc.collect()
        self.assertEqual(Tracked.freed, 3000)

    def test_stored_last_reference_kept(self):
        Tracked.freed = 0
        keep = []
        for i in range(3000):
            keep.append(Point(Tracked()))
        self.assertEqual(Tracked.freed, 0)
        del keep
        gc.collect()
        self.assertEqual(Tracked.freed, 3000)

    def test_class_changes(self):
        for i in range(3000):
            self.assertEqual(vars(Mutable(i)), {"a": i})

        def init(self, a):
            self.b = a * 2

        old = Mutable.__init__
        Mutable.__init__ = init
        try:
            for i in range(3000):
                self.assertEqual(vars(Mutable(i)), {"b": 2 * i})
        finally:
            Mutable.__init__ = old
        for i in range(3000):
            self.assertEqual(vars(Mutable(i)), {"a": i})

    def test_code_replaced(self):
        class C:
            def __init__(self, a):
                self.a = a

        def other(self, a):
            self.z = -a

        for i in range(3000):
            self.assertEqual(vars(C(i)), {"a": i})
        C.__init__.__code__ = other.__code__
        for i in range(3000):
            self.assertEqual(vars(C(i)), {"z": -i})

    def test_metaclass_assigned_later(self):
        class K(metaclass=Meta):
            def __init__(self, a):
                self.a = a

        Meta.calls = 0
        for i in range(3000):
            self.assertEqual(K(i).a, i)
        self.assertEqual(Meta.calls, 3000)

    def test_errors(self):
        for i in range(3000):
            Plain(i)
        with self.assertRaises(TypeError):
            Plain()
        with self.assertRaises(TypeError):
            Plain(1, 2)
        for i in range(3000):
            if i % 1000 == 0:
                with self.assertRaises(TypeError):
                    Plain(i, i)
            else:
                self.assertEqual(Plain(i).a, i)

    def test_subclass_shares_init(self):
        class Sub(Point):
            pass

        for i in range(3000):
            s = Sub(i, 1)
            self.assertIs(type(s), Sub)
            self.assertEqual((s.x, s.y), (i, 1))
            self.assertIs(type(Point(i)), Point)


if __name__ == "__main__":
    unittest.main()
