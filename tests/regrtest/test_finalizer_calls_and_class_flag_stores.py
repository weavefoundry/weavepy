"""Finalizers call `__del__` directly, and a class keeps its attribute
version when a store changes nothing.

A dying instance's Python `__del__` is called with the instance (no bound
method, the function remembered per class version), and storing on a class
the very object its dictionary already holds under the name no longer
invalidates what call sites remembered about the class. These tests pin the
behaviour around both: which `__del__` runs and how its errors are
reported, and that every store that does change something is seen at once.
"""

import gc
import math
import sys
import unittest

N = 3000


def collect():
    gc.collect()


class Finalizers(unittest.TestCase):
    def test_del_runs_once_with_the_instance(self):
        seen = []

        class Tracked:
            def __init__(self, tag):
                self.tag = tag

            def __del__(self):
                seen.append((type(self).__name__, self.tag))

        for i in range(5):
            Tracked(i)
        collect()
        self.assertEqual(seen, [("Tracked", i) for i in range(5)])

    def test_hot_finalizers(self):
        count = [0]

        class Tracked:
            def __del__(self):
                count[0] += 1

        for _ in range(N):
            Tracked()
        collect()
        self.assertEqual(count[0], N)

    def test_inherited_and_overridden(self):
        log = []

        class Base:
            def __del__(self):
                log.append("base")

        class Same(Base):
            pass

        class Own(Base):
            def __del__(self):
                log.append("own")
                Base.__del__(self)

        Same()
        Own()
        collect()
        self.assertEqual(log, ["base", "own", "base"])

    def test_del_replaced_on_the_class(self):
        log = []

        class Tracked:
            def __del__(self):
                log.append("first")

        for _ in range(50):
            Tracked()
        collect()
        Tracked.__del__ = lambda self: log.append("second")
        for _ in range(50):
            Tracked()
        collect()
        del Tracked.__del__
        for _ in range(50):
            Tracked()
        collect()
        self.assertEqual(log, ["first"] * 50 + ["second"] * 50)

    def test_del_that_is_not_a_plain_function(self):
        log = []

        class Recorder:
            def __call__(self, *args):
                log.append(len(args))

        class WithCallable:
            __del__ = Recorder()

        class WithStatic:
            @staticmethod
            def __del__():
                log.append("static")

        WithCallable()
        collect()
        self.assertEqual(log, [0])
        WithStatic()
        collect()
        self.assertEqual(log, [0, "static"])

    def test_error_goes_to_the_unraisable_hook(self):
        caught = []
        old = sys.unraisablehook
        sys.unraisablehook = caught.append
        try:

            class Bad:
                def __del__(self):
                    raise KeyError("in del")

            Bad()
            collect()
        finally:
            sys.unraisablehook = old
        self.assertEqual(len(caught), 1)
        self.assertIsInstance(caught[0].exc_value, KeyError)
        self.assertIn("Bad.__del__", repr(caught[0].object) + str(caught[0].err_msg))
        caught.clear()

    def test_resurrection(self):
        saved = []

        class Phoenix:
            def __del__(self):
                saved.append(self)

        Phoenix()
        collect()
        self.assertEqual(len(saved), 1)
        saved.clear()
        collect()
        self.assertEqual(saved, [])

    def test_del_that_makes_more_garbage(self):
        log = []

        class Inner:
            def __del__(self):
                log.append("inner")

        class Outer:
            def __del__(self):
                log.append("outer")
                Inner()

        for _ in range(20):
            Outer()
        collect()
        self.assertEqual((log.count("outer"), log.count("inner")), (20, 20))


class ClassFlagStores(unittest.TestCase):
    def test_flag_set_per_instance(self):
        class Registry:
            dirty = False
            made = 0

            def __init__(self):
                Registry.dirty = True
                Registry.made += 1

            def read(self):
                return self.dirty, self.made

        for _ in range(N):
            r = Registry()
        self.assertEqual(r.read(), (True, N))
        Registry.dirty = False
        self.assertEqual(r.read(), (False, N))
        Registry.dirty = True
        self.assertEqual((r.dirty, Registry.dirty), (True, True))

    def test_a_change_after_many_same_stores_is_seen(self):
        class Config:
            mode = "a"

            def get(self):
                return self.mode

        c = Config()
        got = []
        for i in range(N):
            Config.mode = "a"
            if i == N - 10:
                Config.mode = "b"
                got.append(c.get())
                Config.mode = "a"
            got.append(c.get())
        self.assertEqual(got.count("b"), 1)
        self.assertEqual(got[-1], "a")

    def test_equal_but_distinct_objects_are_stored(self):
        class Holder:
            items = [1]

        first = Holder.items
        second = [1]
        Holder.items = second
        self.assertIs(Holder.items, second)
        self.assertIsNot(Holder.items, first)
        Holder.zero = 0.0
        Holder.zero = -0.0
        self.assertEqual(math.copysign(1.0, Holder.zero), -1.0)
        nan = float("nan")
        Holder.nan = nan
        Holder.nan = nan
        self.assertIs(Holder.nan, nan)

    def test_same_function_and_descriptor_stored_again(self):
        class Shape:
            def area(self):
                return 1

            size = property(lambda self: 2)

        s = Shape()
        area, size = Shape.__dict__["area"], Shape.__dict__["size"]
        for _ in range(N):
            Shape.area = area
            Shape.size = size
            got = (s.area(), s.size)
        self.assertEqual(got, (1, 2))
        Shape.area = lambda self: 3
        Shape.size = property(lambda self: 4)
        self.assertEqual((s.area(), s.size), (3, 4))

    def test_store_shadowing_an_instance_attribute(self):
        class Thing:
            pass

        t = Thing()
        t.value = "instance"
        for _ in range(100):
            Thing.value = "class"
        self.assertEqual(t.value, "instance")
        prop = property(lambda self: "property")
        Thing.value = prop
        self.assertEqual(t.value, "property")
        Thing.value = prop
        self.assertEqual(t.value, "property")
        del Thing.value
        self.assertEqual(t.value, "instance")

    def test_metaclass_setattr_sees_every_store(self):
        stores = []

        class Meta(type):
            def __setattr__(cls, name, value):
                stores.append((name, value))
                super().__setattr__(name, value)

        class Watched(metaclass=Meta):
            flag = True

        for _ in range(5):
            Watched.flag = True
        self.assertEqual(stores, [("flag", True)] * 5)

    def test_subclasses_see_base_changes(self):
        class Base:
            level = 1

        class Child(Base):
            def get(self):
                return self.level

        c = Child()
        for _ in range(N):
            Base.level = 1
            got = c.get()
        self.assertEqual(got, 1)
        Base.level = 2
        self.assertEqual(c.get(), 2)
        Child.level = 2
        Base.level = 3
        self.assertEqual(c.get(), 2)

    def test_special_methods_stored_again(self):
        class Num:
            def __init__(self, v):
                self.v = v

            def __eq__(self, other):
                return self.v == other.v

            def __hash__(self):
                return hash(self.v)

            def __len__(self):
                return self.v

        eq, hash_, len_ = Num.__dict__["__eq__"], Num.__dict__["__hash__"], Num.__dict__["__len__"]
        for _ in range(200):
            Num.__eq__ = eq
            Num.__hash__ = hash_
            Num.__len__ = len_
            got = (Num(3) == Num(3), len({Num(1), Num(1)}), len(Num(4)))
        self.assertEqual(got, (True, 1, 4))
        Num.__len__ = lambda self: 9
        self.assertEqual(len(Num(4)), 9)
        Num.__hash__ = None
        with self.assertRaises(TypeError):
            hash(Num(1))


if __name__ == "__main__":
    unittest.main()
