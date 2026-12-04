"""One attribute site read over several classes, slotted and plain.

A compiled read keeps a few classes' field positions at the site: a plain
instance attribute's position in the instance's values, or a `__slots__`
member's position in the laid-out record. A read through a remembered
position must give what the full lookup gives: for an unset or deleted
slot, after a class replaces the member, for a subclass that declares the
slot again, for instances that publish their dict, and for sites that see
more classes than they remember. The same loops call tiny functions and
methods over receivers of alternating classes, which the loop tier hands
back to the per-site caches.
"""

import unittest

ROUNDS = 4000


class S1:
    __slots__ = ("a", "b")

    def __init__(self, a):
        self.a = a
        self.b = a + 1

    def m(self):
        return self.a

    @property
    def p(self):
        return self.a


class S2:
    __slots__ = ("b", "a")

    def __init__(self, a):
        self.b = a + 2
        self.a = a

    def m(self):
        return self.a + 1

    @property
    def p(self):
        return self.a + 1


class S3:
    __slots__ = ("x", "y", "a")

    def __init__(self, a):
        self.x = None
        self.y = None
        self.a = a

    def m(self):
        return self.a + 2

    @property
    def p(self):
        return self.a + 2


class S4(S1):
    __slots__ = ("c",)

    def __init__(self, a):
        S1.__init__(self, a)
        self.c = -a


class S5(S1):
    # Declares `a` again: the member read is this class's.
    __slots__ = ("a",)

    def __init__(self, a):
        self.a = a
        self.b = a + 1


class S6(S1):
    # No `__slots__`: instances have a dict next to the laid-out record.
    def __init__(self, a):
        S1.__init__(self, a)
        self.extra = a


class D1:
    def __init__(self, a):
        self.a = a
        self.b = a + 1

    def m(self):
        return self.a

    @property
    def p(self):
        return self.a


class D2:
    def __init__(self, a):
        self.b = a + 2
        self.a = a

    def m(self):
        return self.a + 1

    @property
    def p(self):
        return self.a + 1


class D3:
    def __init__(self, a):
        self.x = None
        self.y = None
        self.a = a

    def m(self):
        return self.a + 2

    @property
    def p(self):
        return self.a + 2


class D4(D1):
    def __init__(self, a):
        self.first = 0
        D1.__init__(self, a)


class D5:
    a = 1000

    def __init__(self, a):
        self.b = a


def rd(o):
    return o.a


def rd_b(o):
    return o.b


def call_m(o):
    return o.m()


def read_p(o):
    return o.p


def loop_inline(objs, n):
    t = 0
    k = len(objs)
    for i in range(n):
        o = objs[i % k]
        t += o.a
    return t


def loop_callee(objs, n):
    t = 0
    k = len(objs)
    for i in range(n):
        t += rd(objs[i % k])
    return t


def loop_list(objs):
    t = 0
    for o in objs:
        t += rd(o)
    return t


def loop_append(objs):
    out = []
    for o in objs:
        out.append(rd(o))
    return out


def loop_filter(objs):
    n = 0
    for o in objs:
        if rd(o) > 50:
            n += 1
    return n


def loop_comp(objs):
    return [rd(o) for o in objs]


def loop_method(objs, n):
    t = 0
    k = len(objs)
    for i in range(n):
        o = objs[i % k]
        t += o.m()
    return t


def loop_method_callee(objs, n):
    t = 0
    k = len(objs)
    for i in range(n):
        t += call_m(objs[i % k])
    return t


def loop_property(objs, n):
    t = 0
    k = len(objs)
    for i in range(n):
        o = objs[i % k]
        t += o.p
    return t


def loop_property_callee(objs, n):
    t = 0
    k = len(objs)
    for i in range(n):
        t += read_p(objs[i % k])
    return t


class SlotSites(unittest.TestCase):
    def check(self, classes):
        objs = [cls(10 * (i + 1)) for i, cls in enumerate(classes)]
        vals = [10 * (i + 1) for i in range(len(classes))]
        k = len(objs)
        n = ROUNDS
        whole, rest = divmod(n, k)
        want = whole * sum(vals) + sum(vals[:rest])
        for _ in range(4):
            self.assertEqual(loop_inline(objs, n), want)
            self.assertEqual(loop_callee(objs, n), want)
        many = objs * 40
        for _ in range(60):
            self.assertEqual(loop_list(many), 40 * sum(vals))
            self.assertEqual(loop_append(many), vals * 40)
            self.assertEqual(loop_comp(many), vals * 40)
            self.assertEqual(loop_filter(many), 40 * sum(1 for v in vals if v > 50))

    def test_one_class(self):
        self.check([S1])

    def test_two_classes(self):
        self.check([S1, S2])

    def test_three_classes(self):
        self.check([S1, S2, S3])

    def test_five_classes(self):
        self.check([S1, S2, S3, S4, S5])

    def test_seven_classes_mixed(self):
        self.check([S1, D1, S2, D2, S3, D3, S6])

    def test_dict_classes(self):
        self.check([D1, D2])
        self.check([D1, D2, D3, D4])

    def test_class_attribute_among_fields(self):
        objs = [D1(1), D5(2), D2(3), S2(4)]
        want = (1 + 1000 + 3 + 4) * (ROUNDS // 4)
        for _ in range(4):
            self.assertEqual(loop_inline(objs, ROUNDS), want)
            self.assertEqual(loop_callee(objs, ROUNDS), want)

    def test_redeclared_slot(self):
        o = S5(7)
        self.assertEqual(rd(o), 7)
        objs = [S1(1), o, S2(2)]
        for _ in range(ROUNDS):
            self.assertEqual(rd(objs[0]), 1)
            self.assertEqual(rd(objs[1]), 7)
            self.assertEqual(rd(objs[2]), 2)
        o.a = 8
        self.assertEqual(rd(o), 8)
        self.assertEqual(rd_b(o), 8)

    def test_unset_slot_raises(self):
        objs = [S1(1), S2(2), S3(3)]
        for _ in range(ROUNDS):
            for o in objs:
                rd(o)
        bare = S2.__new__(S2)
        for _ in range(50):
            with self.assertRaises(AttributeError) as cm:
                rd(bare)
            self.assertEqual(cm.exception.name, "a")
            self.assertIs(cm.exception.obj, bare)
        bare.a = 5
        self.assertEqual(rd(bare), 5)
        self.assertEqual([rd(o) for o in objs], [1, 2, 3])

    def test_deleted_slot_raises(self):
        objs = [S1(1), S2(2)]
        t = 0
        for i in range(ROUNDS):
            t += rd(objs[i & 1])
        self.assertEqual(t, 3 * (ROUNDS // 2))
        del objs[1].a
        for i in range(200):
            if i & 1:
                with self.assertRaises(AttributeError):
                    rd(objs[1])
            else:
                self.assertEqual(rd(objs[0]), 1)
        objs[1].a = 9
        self.assertEqual(rd(objs[1]), 9)

    def test_slot_miss_reaches_getattr_hook(self):
        class H:
            __slots__ = ("a",)

            def __getattr__(self, name):
                return "hook:" + name

        class G:
            __slots__ = ("a",)

            def __init__(self):
                self.a = "set"

        objs = [G(), H()]
        for i in range(ROUNDS):
            self.assertEqual(rd(objs[i & 1]), "hook:a" if i & 1 else "set")
        objs[1].a = "now"
        for i in range(200):
            self.assertEqual(rd(objs[i & 1]), "now" if i & 1 else "set")
        del objs[1].a
        for i in range(200):
            self.assertEqual(rd(objs[i & 1]), "hook:a" if i & 1 else "set")

    def test_member_replaced_on_class(self):
        class P:
            __slots__ = ("a",)

            def __init__(self, a):
                self.a = a

        class Q:
            __slots__ = ("z", "a")

            def __init__(self, a):
                self.z = None
                self.a = a

        objs = [P(1), Q(2)]
        t = 0
        for i in range(ROUNDS):
            t += rd(objs[i & 1])
        self.assertEqual(t, 3 * (ROUNDS // 2))
        member = Q.__dict__["a"]
        Q.a = property(lambda self: 40)
        t = 0
        for i in range(ROUNDS):
            t += rd(objs[i & 1])
        self.assertEqual(t, 41 * (ROUNDS // 2))
        Q.a = 77
        t = 0
        for i in range(200):
            t += rd(objs[i & 1])
        self.assertEqual(t, 78 * 100)
        Q.a = member
        t = 0
        for i in range(ROUNDS):
            t += rd(objs[i & 1])
        self.assertEqual(t, 3 * (ROUNDS // 2))
        del Q.a
        for i in range(100):
            with self.assertRaises(AttributeError):
                rd(objs[1])
            self.assertEqual(rd(objs[0]), 1)

    def test_getattribute_added(self):
        class P:
            __slots__ = ("a",)

            def __init__(self, a):
                self.a = a

        class Q:
            __slots__ = ("a",)

            def __init__(self, a):
                self.a = a

        objs = [P(1), Q(2)]
        for i in range(ROUNDS):
            rd(objs[i & 1])
        Q.__getattribute__ = lambda self, name: "all:" + name
        for i in range(200):
            self.assertEqual(rd(objs[i & 1]), "all:a" if i & 1 else 1)
        del Q.__getattribute__
        for i in range(200):
            self.assertEqual(rd(objs[i & 1]), 2 if i & 1 else 1)

    def test_slots_with_dict_subclass(self):
        objs = [S6(1), S1(2), S6(3)]
        objs[0].__dict__["a"] = "shadow"  # a member is a data descriptor
        t = 0
        for i in range(ROUNDS):
            t += rd(objs[i % 3])
        self.assertEqual(t, 6 * (ROUNDS // 3) + 1)
        self.assertEqual(vars(objs[0])["a"], "shadow")

    def test_class_reassigned(self):
        class P:
            __slots__ = ("a", "b")

        class Q:
            __slots__ = ("a", "b")

            @property
            def twice(self):
                return self.a * 2

        o = P()
        o.a, o.b = 3, 4
        other = S2(10)
        for i in range(ROUNDS):
            self.assertEqual(rd(o if i & 1 else other), 3 if i & 1 else 10)
        o.__class__ = Q
        for i in range(ROUNDS):
            self.assertEqual(rd(o if i & 1 else other), 3 if i & 1 else 10)
        self.assertEqual(o.twice, 6)
        self.assertEqual(rd_b(o), 4)


class DictSites(unittest.TestCase):
    def test_published_dict(self):
        objs = [D1(1), D2(2), D3(3)]
        t = 0
        for i in range(ROUNDS):
            t += rd(objs[i % 3])
        d = vars(objs[1])
        d["a"] = 20
        t = 0
        for i in range(300):
            t += rd(objs[i % 3])
        self.assertEqual(t, 24 * 100)
        del d["a"]
        for i in range(60):
            if i % 3 == 1:
                with self.assertRaises(AttributeError):
                    rd(objs[1])
            else:
                rd(objs[i % 3])
        d["zz"] = 0
        d["a"] = 5
        t = 0
        for i in range(300):
            t += rd(objs[i % 3])
        self.assertEqual(t, 9 * 100)

    def test_attribute_added_late(self):
        objs = [D1(1), D5(2)]
        t = 0
        for i in range(ROUNDS):
            t += rd(objs[i & 1])
        self.assertEqual(t, 1001 * (ROUNDS // 2))
        objs[1].a = 6
        t = 0
        for i in range(ROUNDS):
            t += rd(objs[i & 1])
        self.assertEqual(t, 7 * (ROUNDS // 2))
        del objs[1].a
        t = 0
        for i in range(200):
            t += rd(objs[i & 1])
        self.assertEqual(t, 1001 * 100)

    def test_instances_of_one_class_with_different_shapes(self):
        x = D1(1)
        y = D1(2)
        y.c = 0
        del y.a
        y.a = 22
        z = D2(3)
        t = 0
        for i in range(ROUNDS):
            t += rd((x, y, z)[i % 3])
        self.assertEqual(t, 26 * (ROUNDS // 3) + 1)


class MethodAndPropertySites(unittest.TestCase):
    def check(self, classes, plus):
        objs = [cls(10) for cls in classes]
        k = len(objs)
        whole, rest = divmod(ROUNDS, k)
        vals = [10 + p for p in plus]
        want = whole * sum(vals) + sum(vals[:rest])
        for _ in range(5):
            self.assertEqual(loop_method(objs, ROUNDS), want)
            self.assertEqual(loop_method_callee(objs, ROUNDS), want)
            self.assertEqual(loop_property(objs, ROUNDS), want)
            self.assertEqual(loop_property_callee(objs, ROUNDS), want)

    def test_two_slotted(self):
        self.check([S1, S2], [0, 1])

    def test_three_slotted(self):
        self.check([S1, S2, S3], [0, 1, 2])

    def test_two_plain(self):
        self.check([D1, D2], [0, 1])

    def test_six_mixed(self):
        self.check([S1, D2, S3, D1, S2, D3], [0, 1, 2, 0, 1, 2])

    def test_method_replaced_between_runs(self):
        class A:
            def __init__(self, a):
                self.a = a

            def m(self):
                return self.a

        class B(A):
            def m(self):
                return self.a + 100

        objs = [A(1), B(2)]
        for _ in range(4):
            self.assertEqual(loop_method(objs, ROUNDS), 103 * (ROUNDS // 2))
        B.m = lambda self: -self.a
        for _ in range(4):
            self.assertEqual(loop_method(objs, ROUNDS), -1 * (ROUNDS // 2))
        objs[0].m = lambda: 5
        for _ in range(4):
            self.assertEqual(loop_method(objs, ROUNDS), 3 * (ROUNDS // 2))
        del B.m
        for _ in range(4):
            self.assertEqual(loop_method(objs, ROUNDS), 7 * (ROUNDS // 2))

    def test_getter_over_unset_and_deleted_slots(self):
        class P:
            __slots__ = ("a", "b")

            def __init__(self, a):
                self.a = a

            @property
            def p(self):
                return self.a

        class Q(P):
            __slots__ = ()

        class R(P):
            __slots__ = ("c",)

        objs = [P(1), Q(2), R(3)]
        for _ in range(4):
            self.assertEqual(loop_property(objs, ROUNDS), 6 * (ROUNDS // 3) + 1)
            self.assertEqual(loop_property_callee(objs, ROUNDS), 6 * (ROUNDS // 3) + 1)
        bare = Q.__new__(Q)
        for _ in range(60):
            with self.assertRaises(AttributeError) as cm:
                read_p(bare)
            self.assertEqual(cm.exception.name, "a")
            self.assertEqual(read_p(objs[1]), 2)
        del objs[1].a
        for _ in range(60):
            with self.assertRaises(AttributeError):
                read_p(objs[1])
            self.assertEqual(read_p(objs[0]), 1)
            self.assertEqual(read_p(objs[2]), 3)
        objs[1].a = 20
        for _ in range(4):
            self.assertEqual(loop_property(objs, ROUNDS), 24 * (ROUNDS // 3) + 1)

    def test_getter_after_member_replaced(self):
        class P:
            __slots__ = ("a",)

            def __init__(self, a):
                self.a = a

            @property
            def p(self):
                return self.a

        class Q(P):
            __slots__ = ()

        class E(P):
            pass

        objs = [P(1), Q(2), E(3)]
        want = 6 * (ROUNDS // 3) + 1
        for _ in range(4):
            self.assertEqual(loop_property(objs, ROUNDS), want)
            self.assertEqual(loop_property_callee(objs, ROUNDS), want)
        objs[2].__dict__["a"] = "shadow"  # the member still wins
        for _ in range(2):
            self.assertEqual(loop_property_callee(objs, ROUNDS), want)
        Q.a = 50
        for _ in range(4):
            self.assertEqual(loop_property(objs, ROUNDS), 54 * (ROUNDS // 3) + 1)
            self.assertEqual(loop_property_callee(objs, ROUNDS), 54 * (ROUNDS // 3) + 1)
        del Q.a
        E.a = property(lambda self: 300)
        for _ in range(4):
            self.assertEqual(loop_property(objs, ROUNDS), 303 * (ROUNDS // 3) + 1)
            self.assertEqual(loop_property_callee(objs, ROUNDS), 303 * (ROUNDS // 3) + 1)
        del E.a
        for _ in range(4):
            self.assertEqual(loop_property_callee(objs, ROUNDS), want)

    def test_getter_over_dict_shapes(self):
        class A:
            def __init__(self, a):
                self.a = a

            @property
            def p(self):
                return self.a

        class B(A):
            def __init__(self, a):
                self.z = 0
                self.a = a

        class C(A):
            a = 700

            def __init__(self, a):
                self.z = a

        objs = [A(1), B(2), C(3)]
        want = 703 * (ROUNDS // 3) + 1
        for _ in range(4):
            self.assertEqual(loop_property(objs, ROUNDS), want)
            self.assertEqual(loop_property_callee(objs, ROUNDS), want)
        objs[2].a = 9
        for _ in range(4):
            self.assertEqual(loop_property_callee(objs, ROUNDS), 12 * (ROUNDS // 3) + 1)
        del objs[1].a
        for _ in range(30):
            with self.assertRaises(AttributeError):
                read_p(objs[1])
            self.assertEqual(read_p(objs[0]), 1)
            self.assertEqual(read_p(objs[2]), 9)
        vars(objs[1])["a"] = 5
        for _ in range(4):
            self.assertEqual(loop_property(objs, ROUNDS), 15 * (ROUNDS // 3) + 1)
        B.p = property(lambda self: -1)
        for _ in range(4):
            self.assertEqual(loop_property(objs, ROUNDS), 9 * (ROUNDS // 3) + 1)
            self.assertEqual(loop_property_callee(objs, ROUNDS), 9 * (ROUNDS // 3) + 1)

    def test_missing_method_on_surprise_receiver(self):
        class A:
            def m(self):
                return 1

        class B:
            pass

        objs = [A()]
        for _ in range(4):
            self.assertEqual(loop_method(objs, ROUNDS), ROUNDS)
        objs.append(B())
        for _ in range(20):
            with self.assertRaises(AttributeError) as cm:
                loop_method(objs, ROUNDS)
            self.assertEqual(cm.exception.name, "m")
        objs[1] = 7
        for _ in range(5):
            with self.assertRaises(AttributeError):
                loop_method(objs, ROUNDS)


if __name__ == "__main__":
    unittest.main()
