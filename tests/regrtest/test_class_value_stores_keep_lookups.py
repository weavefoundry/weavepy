"""A class attribute store that only replaces a value keeps the class's
name lookups.

The MRO lookup cache holds where each name resolves, not what it resolves
to, so a store that replaces the value of an entry a class already has
(`Counter.count += 1`, `Config.mode = "b"`) no longer empties it. These
tests pin what must still be seen at once: the new value everywhere, and
every change to where a name resolves (a name added or deleted on any class
of the MRO, a base swapped, a descriptor taking a plain value's place).
"""

import unittest

N = 3000


class ValueStores(unittest.TestCase):
    def test_counter_per_instance(self):
        class Counted:
            count = 0

            def __init__(self, v):
                Counted.count += 1
                self.v = v

            def get(self):
                return self.v + self.count

        total = 0
        for i in range(N):
            total += Counted(i).get()
        self.assertEqual(Counted.count, N)
        self.assertEqual(total, sum(i + i + 1 for i in range(N)))

    def test_constructor_that_names_its_own_class(self):
        class Scaled:
            base = 3
            made = []

            def __init__(self, v):
                self.v = v + Scaled.base
                if v == N - 1:
                    Scaled.made.append(self)

        class Linked:
            head = None

            def __init__(self, v):
                self.v = v
                self.prev = Linked.head
                Linked.head = self

        total = 0
        for i in range(N):
            total += Scaled(i).v
            Linked(i)
        self.assertEqual(total, sum(range(N)) + 3 * N)
        self.assertEqual([s.v for s in Scaled.made], [N + 2])
        self.assertEqual((Linked.head.v, Linked.head.prev.v), (N - 1, N - 2))
        Scaled.base = 10
        self.assertEqual(Scaled(1).v, 11)

    def test_new_values_seen_through_instances_and_subclasses(self):
        class Base:
            level = 0
            name = "base"

            def read(self):
                return self.level, self.name

        class Child(Base):
            pass

        c = Child()
        for i in range(N):
            Base.level = i
            Base.name = "n%d" % (i & 3)
            got = (c.read(), Child.level, Base.level, getattr(c, "level"))
        self.assertEqual(got, ((N - 1, "n%d" % ((N - 1) & 3)), N - 1, N - 1, N - 1))

    def test_through_class_object_and_type(self):
        class Tot:
            total = 0

            def add(self, x):
                self.__class__.total += x
                type(self).total += 1

        t = Tot()
        for i in range(N):
            t.add(i)
        self.assertEqual(Tot.total, sum(range(N)) + N)

    def test_setattr_and_vars(self):
        class Cfg:
            a = 1
            b = 2

        c = Cfg()
        for i in range(200):
            setattr(Cfg, "b", i)
            got = (getattr(c, "b"), vars(Cfg)["b"], Cfg.__dict__["a"])
        self.assertEqual(got, (199, 199, 1))


class ShapeChanges(unittest.TestCase):
    def churn(self, cls, name):
        for i in range(50):
            setattr(cls, name, i)

    def test_subclass_gains_and_loses_the_name(self):
        class Base:
            x = "base"

        class Child(Base):
            pass

        c = Child()
        self.churn(Base, "x")
        self.assertEqual(c.x, 49)
        Child.x = "child"
        self.assertEqual((c.x, Child.x, Base.x), ("child", "child", 49))
        self.churn(Base, "x")
        self.churn(Child, "x")
        self.assertEqual((c.x, Base.x), (49, 49))
        Child.x = "mine"
        del Child.x
        self.assertEqual((c.x, hasattr(Child, "x"), "x" in vars(Child)), (49, True, False))

    def test_earlier_base_gains_the_name(self):
        class A:
            pass

        class B:
            x = "b"

        class C(A, B):
            pass

        c = C()
        self.churn(B, "x")
        self.assertEqual(c.x, 49)
        A.x = "a"
        self.assertEqual((c.x, C.x), ("a", "a"))
        self.churn(A, "x")
        self.churn(B, "x")
        self.assertEqual(c.x, 49)
        B.x = "b again"
        del A.x
        self.assertEqual((c.x, C.x), ("b again", "b again"))

    def test_absent_names_appear(self):
        class Thing:
            present = 1

        t = Thing()
        for i in range(50):
            Thing.present = i
            self.assertFalse(hasattr(t, "later"))
            self.assertFalse(hasattr(Thing, "later"))
        Thing.later = "now"
        self.assertEqual((t.later, Thing.later), ("now", "now"))
        del Thing.later
        self.assertFalse(hasattr(t, "later"))

    def test_entries_shift_when_an_earlier_one_is_deleted(self):
        class Cfg:
            a = 1
            b = 2
            c = 3

        o = Cfg()
        self.churn(Cfg, "c")
        self.assertEqual((o.a, o.b, o.c), (1, 2, 49))
        del Cfg.a
        self.assertEqual((o.b, o.c, hasattr(o, "a")), (2, 49, False))
        Cfg.d = 4
        Cfg.a = "back"
        self.churn(Cfg, "b")
        self.assertEqual((o.a, o.b, o.c, o.d), ("back", 49, 49, 4))

    def test_descriptor_takes_a_plain_values_place_and_back(self):
        class Shape:
            size = 1

            def area(self):
                return "first"

        s = Shape()
        s.__dict__["size"] = "instance"
        self.churn(Shape, "size")
        self.assertEqual(s.size, "instance")
        Shape.size = property(lambda self: "property")
        self.assertEqual(s.size, "property")
        Shape.size = 7
        self.assertEqual(s.size, "instance")
        del s.__dict__["size"]
        self.assertEqual(s.size, 7)
        for i in range(50):
            Shape.area = lambda self, i=i: i
            got = s.area()
        self.assertEqual(got, 49)
        Shape.area = staticmethod(lambda: "static")
        self.assertEqual(s.area(), "static")

    def test_methods_follow_changes_between_value_stores(self):
        class Base:
            ticks = 0

            def step(self):
                return "base"

        class Kid(Base):
            def step(self):
                return "kid"

        def call(o):
            return o.step()

        k = Kid()
        seen = []
        for i in range(N):
            Base.ticks = i
            Kid.ticks = -i
            if i == N // 2:
                Kid.step = lambda self: "patched"
            elif i == N // 2 + 50:
                del Kid.step
            elif i == N // 2 + 100:
                Base.step = lambda self: "new base"
            elif i == N // 2 + 150:
                k.step = lambda: "instance"
            elif i == N // 2 + 200:
                del k.step
            got = call(k)
            if not seen or seen[-1] != got:
                seen.append(got)
        self.assertEqual(seen, ["kid", "patched", "base", "new base", "instance", "new base"])

    def test_kind_changes_of_a_plain_value(self):
        class Slot:
            mark = "text"

            def read(self):
                return self.mark

        s = Slot()
        seen = []
        for value in ("a", "b", 1, 2, None, None, 2.5, (1,), [1], "back", len, Slot.read, 7):
            for _ in range(60):
                Slot.mark = value
                got = s.read()
            seen.append(got if not callable(got) else got.__name__)
        self.assertEqual(
            seen, ["a", "b", 1, 2, None, None, 2.5, (1,), [1], "back", "len", "read", 7]
        )
        s.mark = "own"
        Slot.mark = "class"
        self.assertEqual(s.read(), "own")

    def test_bases_swapped(self):
        class One:
            tag = "one"

        class Two:
            tag = "two"

        class User(One):
            pass

        u = User()
        self.churn(One, "tag")
        self.assertEqual(u.tag, 49)
        User.__bases__ = (Two,)
        self.assertEqual(u.tag, "two")
        self.churn(Two, "tag")
        self.churn(One, "tag")
        self.assertEqual(u.tag, 49)
        Two.tag = "two again"
        self.assertEqual(u.tag, "two again")

    def test_metaclass_attribute_and_class_attribute(self):
        class Meta(type):
            shared = "meta"

        class Klass(metaclass=Meta):
            pass

        self.assertEqual(Klass.shared, "meta")
        self.churn(Meta, "shared")
        self.assertEqual(Klass.shared, 49)
        Klass.shared = "class"
        self.assertEqual(Klass.shared, "class")
        self.churn(Klass, "shared")
        self.assertEqual((Klass.shared, Meta.shared), (49, 49))
        del Klass.shared
        Meta.shared = "meta again"
        self.assertEqual(Klass.shared, "meta again")

    def test_special_names_still_take_effect(self):
        class Num:
            def __init__(self, v):
                self.v = v

            def __len__(self):
                return self.v

            scale = 1

        n = Num(3)
        for i in range(100):
            Num.scale = i
            Num.__len__ = lambda self, i=i: self.v + i
            got = len(n)
        self.assertEqual(got, 102)
        Num.__eq__ = lambda self, other: True
        self.assertTrue(n == object())
        Num.__eq__ = lambda self, other: False
        self.assertFalse(n == n)


if __name__ == "__main__":
    unittest.main()
