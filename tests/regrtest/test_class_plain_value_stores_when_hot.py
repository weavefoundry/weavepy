"""A class whose plain values keep being replaced keeps its version.

A store that replaces one plain data value of a class with another of its
kind (`Counted.count += 1`, `Config.mode = "b"`, `Node.seen = [...]`) no
longer moves the class's attribute version when nothing remembers such a
value under it: every site that holds a method, a field's place or a
constructor plan for the class keeps it. What would remember the value
itself remembers where it lives and reads it at each use.

These tests pin what every read must still see at once, in loops hot
enough for each tier: the new value through the class, an instance, a
subclass, `type(self)`, `cls`, `getattr`, a property, a method and a
comprehension; a value of another kind, a descriptor or a deletion taking
its place; containers that the store frees; and instances that shadow the
name.
"""

import unittest

N = 4000


class Counters(unittest.TestCase):
    def test_counter_bumped_in_init(self):
        class K:
            n = 0

            def __init__(self, a):
                self.a = a
                K.n += 1

            def get(self):
                return self.a

        total = 0
        for i in range(N):
            total += K(i).get()
            self.assertEqual(K.n, i + 1)
        self.assertEqual(total, N * (N - 1) // 2)

    def test_ids_handed_out_in_order(self):
        class Ids:
            nxt = 0

            def __init__(self):
                self.id = Ids.nxt
                Ids.nxt += 1

        got = [Ids().id for _ in range(N)]
        self.assertEqual(got, list(range(N)))
        self.assertEqual(Ids.nxt, N)

    def test_counter_through_type_of_self(self):
        class Cn:
            n = 0

            def __init__(self):
                type(self).n += 1

            def seen(self):
                return type(self).n, self.n, self.__class__.n

        for i in range(N):
            self.assertEqual(Cn().seen(), (i + 1, i + 1, i + 1))

    def test_counter_in_a_class_method(self):
        class Cm:
            n = 0

            @classmethod
            def make(cls):
                cls.n += 1
                return cls()

            @classmethod
            def count(cls):
                return cls.n

        for i in range(N):
            Cm.make()
            self.assertEqual(Cm.count(), i + 1)
            self.assertEqual(Cm.n, i + 1)

    def test_counter_on_a_base_seen_by_subclasses(self):
        class Shape:
            count = 0

            def __init__(self, name):
                self._name = name
                Shape.count += 1

            @property
            def name(self):
                return self._name

            def area(self):
                raise NotImplementedError

            def describe(self):
                return "%s:%d:%d" % (self.name, self.area(), self.count)

        class Rect(Shape):
            def __init__(self, w, h):
                super().__init__("rect")
                self.w = w
                self.h = h

            def area(self):
                return self.w * self.h

        class Square(Rect):
            def __init__(self, s):
                super().__init__(s, s)

            @property
            def name(self):
                return "square"

        class Circle(Shape):
            def __init__(self, r):
                super().__init__("circle")
                self.r = r

            def area(self):
                return 3 * self.r * self.r

        for i in range(N // 2):
            shapes = [Rect(i, 2), Square(i), Circle(i)]
            want = 3 * (i + 1)
            self.assertEqual(
                [s.describe() for s in shapes],
                [
                    "rect:%d:%d" % (i * 2, want),
                    "square:%d:%d" % (i * i, want),
                    "circle:%d:%d" % (3 * i * i, want),
                ],
            )
            self.assertEqual((Rect.count, Square.count, Circle.count), (want,) * 3)

    def test_two_counters_and_a_constant(self):
        class Stats:
            LIMIT = 10
            hits = 0
            misses = 0

            def __init__(self, v):
                self.v = v

            def note(self):
                if self.v % 3:
                    Stats.hits += 1
                else:
                    Stats.misses += 1
                return self.v < self.LIMIT

        low = 0
        for i in range(N):
            low += Stats(i).note()
            self.assertEqual(Stats.hits + Stats.misses, i + 1)
        self.assertEqual(low, 10)
        self.assertEqual(Stats.misses, len(range(0, N, 3)))


class EveryRead(unittest.TestCase):
    def reads(self, C, D, c, d):
        """Every way this test reads `x`, each of which must be current."""
        return [
            C.x,
            D.x,
            c.x,
            d.x,
            type(c).x,
            c.__class__.x,
            getattr(C, "x"),
            getattr(d, "x"),
            c.via_self(),
            d.via_self(),
            c.via_class(),
            C.via_cls(),
            D.via_cls(),
            c.prop,
            d.prop,
            [o.x for o in (c, d)][1],
            C.__dict__["x"],
            vars(C)["x"],
        ]

    def classes(self, first):
        class C:
            x = first

            def via_self(self):
                return self.x

            def via_class(self):
                return C.x

            @classmethod
            def via_cls(cls):
                return cls.x

            @property
            def prop(self):
                return self.x

        class D(C):
            pass

        return C, D

    def check_values(self, values):
        C, D = self.classes(values[0])
        c, d = C(), D()
        for i in range(N):
            v = values[i % len(values)]
            C.x = v
            got = self.reads(C, D, c, d)
            for g in got:
                self.assertIs(g, v)

    def test_ints(self):
        self.check_values([10**6 + i for i in range(7)])

    def test_small_ints_and_bools_apart(self):
        self.check_values([1, 2, 3])
        self.check_values([True, False])

    def test_strings(self):
        self.check_values(["a" * 5, "b" * 6, "mode-%d" % 3])

    def test_floats(self):
        self.check_values([1.5, 2.5, 3.25])

    def test_none_and_back(self):
        self.check_values([None, None])

    def test_tuples_lists_dicts_sets(self):
        self.check_values([(1, 2), (3,), ()])
        self.check_values([[1], [2, 3], []])
        self.check_values([{"a": 1}, {}, {"b": 2}])
        self.check_values([{1}, {2, 3}, set()])
        self.check_values([frozenset({1}), frozenset(), frozenset({2})])
        self.check_values([b"ab", b"", b"cde"])
        self.check_values([2**70, 2**71, 2**72 + 1])

    def test_kinds_in_turn(self):
        self.check_values([1, "a", None, 2.5, (1,), [1], {"k": 1}, True, 2**80, b"x"])

    def test_fresh_containers_each_store(self):
        # The store frees the list it replaces: nothing may still hold it.
        C, D = self.classes([0])
        c, d = C(), D()
        for i in range(N):
            C.x = [i, i + 1]
            self.assertEqual(C.x[0], i)
            self.assertEqual(d.x[1], i + 1)
            self.assertEqual(c.via_self()[0], i)
            self.assertEqual(D.via_cls()[1], i + 1)
            self.assertEqual(c.prop, [i, i + 1])

    def test_fresh_strings_each_store(self):
        C, D = self.classes("s")
        c, d = C(), D()
        for i in range(N):
            C.x = "v%d" % i
            self.assertEqual(C.x, "v%d" % i)
            self.assertEqual(d.x, "v%d" % i)
            self.assertEqual(c.via_class(), "v%d" % i)
            self.assertEqual(d.prop, "v%d" % i)

    def test_store_through_a_subclass_then_the_base(self):
        C, D = self.classes(0)
        c, d = C(), D()
        for i in range(N):
            C.x = i
            self.assertEqual((C.x, D.x, c.x, d.x), (i, i, i, i))
        # The subclass gets its own entry: the base's stores pass it by.
        D.x = held = -1
        for i in range(N):
            C.x = i
            self.assertEqual((C.x, D.x, c.x, d.x), (i, held, i, held))
            D.x = held = -i - 2
            self.assertEqual((C.x, D.x, c.x, d.x), (i, held, i, held))
        del D.x
        for i in range(100):
            C.x = i
            self.assertEqual((C.x, D.x, c.x, d.x), (i, i, i, i))

    def test_setattr_and_type_of_self_stores(self):
        C, D = self.classes(0)
        c, d = C(), D()
        for i in range(N):
            if i % 3 == 0:
                setattr(C, "x", i)
            elif i % 3 == 1:
                type(c).x = i
            else:
                c.__class__.x = i
            self.assertEqual(self.reads(C, D, c, d), [i] * 18)


class OtherThingsTakeThePlace(unittest.TestCase):
    def test_an_instance_shadows_the_name(self):
        class C:
            x = 0

            def get(self):
                return self.x

        plain, own = C(), C()
        own.x = "mine"
        for i in range(N):
            C.x = i
            self.assertEqual(plain.get(), i)
            self.assertEqual(own.get(), "mine")
            self.assertEqual(plain.x, i)
            self.assertEqual(own.x, "mine")
        del own.x
        self.assertEqual(own.get(), N - 1)
        plain.x = "late"
        self.assertEqual(plain.get(), "late")
        C.x = -1
        self.assertEqual((plain.get(), own.get()), ("late", -1))

    def test_a_property_takes_a_counters_place(self):
        class C:
            x = 0

            def get(self):
                return self.x

        c = C()
        for i in range(N):
            C.x = i
            self.assertEqual(c.get(), i)
        C.x = property(lambda self: "prop")
        self.assertEqual(c.get(), "prop")
        self.assertEqual(c.x, "prop")
        self.assertIsInstance(C.x, property)
        C.x = 7
        for i in range(N):
            self.assertEqual(c.get(), 7)
            C.x = 7
        C.x = 8
        self.assertEqual((c.get(), C.x), (8, 8))

    def test_a_function_takes_a_counters_place(self):
        class C:
            x = 0

            def call(self):
                return self.x

        c = C()
        for i in range(N):
            C.x = i
            self.assertEqual(c.call(), i)
        C.x = lambda self: "bound"
        self.assertEqual(c.call()(), "bound")
        self.assertEqual(c.x(), "bound")
        C.x = 3
        self.assertEqual((c.call(), c.x, C.x), (3, 3, 3))

    def test_the_name_is_deleted_and_a_base_answers(self):
        class B:
            x = "base"

        class C(B):
            x = 0

            def get(self):
                return self.x

        c = C()
        for i in range(N):
            C.x = i
            self.assertEqual((c.get(), C.x), (i, i))
        del C.x
        self.assertEqual((c.get(), C.x, c.x), ("base",) * 3)
        for i in range(N):
            B.x = i
            self.assertEqual((c.get(), C.x, c.x), (i, i, i))
        C.x = "own again"
        self.assertEqual((c.get(), C.x, c.x), ("own again",) * 3)

    def test_methods_replaced_between_counter_stores(self):
        class C:
            n = 0

            def step(self):
                C.n += 1
                return 1

        c = C()
        total = 0
        for i in range(N):
            total += c.step()
            if i == N // 2:
                C.step = lambda self: 2
        self.assertEqual(C.n, N // 2 + 1)
        self.assertEqual(total, N // 2 + 1 + 2 * (N - N // 2 - 1))

    def test_a_data_descriptor_added_on_a_base(self):
        class B:
            pass

        class C(B):
            n = 0

            def __init__(self):
                self.v = 1
                C.n += 1

            def get(self):
                return self.v

        objs = [C() for _ in range(N)]
        self.assertEqual(sum(o.get() for o in objs), N)
        B.v = property(lambda self: 5, lambda self, value: None)
        self.assertEqual(sum(o.get() for o in objs), 5 * N)
        made = C()
        self.assertEqual((made.get(), C.n), (5, N + 1))


class KindsThroughInstances(unittest.TestCase):
    """A site that read a plain class value through an instance, then
    meets a function, a staticmethod or a classmethod under the name:
    each read gives what the entry's `__get__` gives, never the entry."""

    def show(self, v):
        t = type(v).__name__
        if t in ("method", "function"):
            try:
                return ("call", v())
            except TypeError:
                return "raw function"
        if t in ("staticmethod", "classmethod", "property"):
            return "raw " + t
        return v

    def make(self, kind, i):
        if kind == 0:
            return i, i
        if kind == 1:
            return (lambda self, i=i: ("meth", i)), ("call", ("meth", i))
        if kind == 2:
            return staticmethod(lambda i=i: ("static", i)), ("call", ("static", i))
        if kind == 3:
            return (
                classmethod(lambda cls, i=i: ("cm", i)),
                ("call", ("cm", i)),
            )
        if kind == 4:
            return property(lambda self, i=i: ("prop", i)), ("prop", i)
        return "s%d" % i, "s%d" % i

    def run_kinds(self, slotted, steps):
        class A:
            x = 0

            def rx(self):
                return self.x

        if slotted:
            class S(A):
                __slots__ = ("own",)
        else:
            class S(A):
                pass

        class P(A):
            pass

        objs = [S(), P()]
        readers = [lambda o: o.x, lambda o: o.rx(), lambda o: getattr(o, "x")]
        want = {A: 0}
        for step in range(steps):
            kind = (step * 7 + step // 13) % 6
            cls = [A, S, P][(step // 5) % 3]
            value, shown = self.make(kind, step)
            cls.x = value
            want[cls] = shown
            if step % 11 == 0:
                for c in (S, P):
                    if "x" in c.__dict__:
                        del c.x
                        del want[c]
            for o in objs:
                expect = want.get(type(o), want[A])
                for f in readers:
                    self.assertEqual(self.show(f(o)), expect)

    def test_plain_subclasses(self):
        self.run_kinds(False, N)

    def test_a_slotted_subclass(self):
        self.run_kinds(True, N)

    def test_long_runs_of_each_kind(self):
        class A:
            x = 0

            def rx(self):
                return self.x

        a = A()
        for kind in (0, 1, 0, 2, 0, 3, 5, 4, 0, 1, 2, 3, 0):
            for i in range(600):
                value, shown = self.make(kind, i)
                A.x = value
                self.assertEqual(self.show(a.rx()), shown)
                self.assertEqual(self.show(a.x), shown)


class Layouts(unittest.TestCase):
    def test_slots_class_with_a_counter(self):
        class P:
            __slots__ = ("a", "b")
            made = 0

            def __init__(self, a, b):
                self.a = a
                self.b = b
                P.made += 1

            def total(self):
                return self.a + self.b + self.made

        for i in range(N):
            self.assertEqual(P(i, 1).total(), i + 1 + i + 1)

    def test_metaclass_counter(self):
        class Meta(type):
            calls = 0

            def __call__(cls, *args):
                Meta.calls += 1
                return super().__call__(*args)

        class C(metaclass=Meta):
            def __init__(self, v):
                self.v = v

        total = 0
        for i in range(N):
            total += C(i).v
            self.assertEqual(Meta.calls, i + 1)
            self.assertEqual(C.calls, i + 1)
        self.assertEqual(total, N * (N - 1) // 2)

    def test_flag_flipped_per_call(self):
        class Guard:
            busy = False
            depth = 0

            def run(self, f):
                if Guard.busy:
                    return "busy"
                Guard.busy = True
                Guard.depth += 1
                try:
                    return f(self)
                finally:
                    Guard.depth -= 1
                    Guard.busy = False

        g = Guard()
        for i in range(N):
            self.assertEqual(g.run(lambda s: s.run(lambda t: "inner")), "busy")
            self.assertEqual(g.run(lambda s: (Guard.busy, Guard.depth, s.busy)), (True, 1, True))
            self.assertEqual((Guard.busy, Guard.depth), (False, 0))

    def test_registry_list_replaced_and_appended(self):
        class Reg:
            items = []
            names = {}

            @classmethod
            def add(cls, v):
                cls.items = cls.items + [v]
                cls.names = dict(cls.names, **{"k%d" % (v % 5): v})
                return len(cls.items)

        for i in range(300):
            self.assertEqual(Reg.add(i), i + 1)
            self.assertEqual(Reg.items[-1], i)
            self.assertEqual(Reg().items[0], 0)
            self.assertEqual(Reg.names["k%d" % (i % 5)], i)

    def test_many_classes_one_site(self):
        classes = []
        for k in range(8):
            class C:
                n = 0

                def bump(self):
                    type(self).n += 1
                    return self.n

            classes.append(C)
        objs = [c() for c in classes]
        for i in range(N // 4):
            for k, o in enumerate(objs):
                self.assertEqual(o.bump(), i + 1)
        self.assertEqual([c.n for c in classes], [N // 4] * 8)


if __name__ == "__main__":
    unittest.main()
