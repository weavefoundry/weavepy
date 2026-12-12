"""One attribute site that sees more receiver classes than its caches
hold: a read of an instance attribute, of a class's value, of a
`__slots__` member or of a property, a method call, and a store. Each
gives what a fresh lookup gives, before and after the site goes
megamorphic, and after a class or an instance changes under it: a
descriptor added to or removed from a class, an instance that shadows a
class value or a method, a `__getattr__` or `__setattr__` installed late,
a deleted attribute, an unset slot, a replaced `__dict__` and a
reassigned `__class__`."""
import unittest

ROUNDS = 3000
K = 12


def make(k=K, base=object, **extra):
    """`k` classes over `base`, an instance of each, with attributes."""
    out = []
    for i in range(k):
        ns = {"tag": ("t", i), "num": i, "blob": b"b%d" % i,
              "fs": frozenset((i,)), "big": 1 << (70 + i)}
        ns.update(extra)
        cls = type("C%d" % i, (base,), ns)
        o = cls()
        o.a = i * 10
        o.b = str(i)
        out.append(o)
    return out


def read_a(objs):
    total = 0
    for o in objs:
        total += o.a
    return total


def read_tag(objs):
    return [o.tag for o in objs]


def read_num(objs):
    total = 0
    for o in objs:
        total += o.num
    return total


def read_values(objs):
    return [(o.blob, o.fs, o.big) for o in objs]


def read_chain(objs):
    # A receiver on the stack rather than in a local.
    return [o.peer.a for o in objs]


def call_m(objs):
    return [o.m() for o in objs]


def call_m1(objs, x):
    total = 0
    for o in objs:
        total += o.m1(x)
    return total


def read_p(objs):
    return [o.p for o in objs]


def store_a(objs, v):
    for o in objs:
        o.a = v


def store_new(objs, v):
    for o in objs:
        o.fresh = v


def read_x(objs):
    return [o.x for o in objs]


def store_x(objs, v):
    for o in objs:
        o.x = v


def warm(f, *args):
    r = None
    for _ in range(ROUNDS):
        r = f(*args)
    return r


class InstanceAttributes(unittest.TestCase):
    def test_reads_follow_each_instance(self):
        objs = make()
        self.assertEqual(warm(read_a, objs), sum(i * 10 for i in range(K)))
        objs[7].a = 1000
        self.assertEqual(read_a(objs), sum(i * 10 for i in range(K)) - 70 + 1000)

    def test_a_deleted_attribute_raises_or_falls_to_the_class(self):
        objs = make()
        warm(read_a, objs)
        del objs[3].a
        with self.assertRaises(AttributeError):
            read_a(objs)
        type(objs[3]).a = 5
        self.assertEqual(read_a(objs), sum(i * 10 for i in range(K)) - 30 + 5)

    def test_a_property_added_to_one_class_wins(self):
        objs = make()
        warm(read_a, objs)
        type(objs[5]).a = property(lambda self: -1)
        self.assertEqual(read_a(objs), sum(i * 10 for i in range(K)) - 50 - 1)
        del type(objs[5]).a
        self.assertEqual(read_a(objs), sum(i * 10 for i in range(K)))

    def test_instances_laid_out_in_another_order(self):
        objs = make()
        warm(read_a, objs)
        other = type(objs[2])()
        other.b = "first"
        other.z = 1
        other.a = 77
        self.assertEqual(read_a(objs + [other]), sum(i * 10 for i in range(K)) + 77)

    def test_a_replaced_dict(self):
        objs = make()
        warm(read_a, objs)
        objs[4].__dict__ = {"a": 3}
        vars(objs[6])["a"] = 4
        self.assertEqual(read_a(objs), sum(i * 10 for i in range(K)) - 40 - 60 + 7)
        objs[4].__dict__ = {}
        with self.assertRaises(AttributeError):
            read_a(objs)

    def test_a_reassigned_class(self):
        objs = make()
        warm(read_a, objs)

        class Other:
            a = "class value"

        o = objs[1]
        del o.a
        o.__class__ = Other
        with self.assertRaises(TypeError):
            read_a(objs)
        self.assertEqual(o.a, "class value")

    def test_getattr_answers_a_missing_name(self):
        objs = make()
        warm(read_a, objs)
        cls = type(objs[9])
        cls.__getattr__ = lambda self, name: 123
        del objs[9].a
        self.assertEqual(read_a(objs), sum(i * 10 for i in range(K)) - 90 + 123)

    def test_getattribute_installed_late(self):
        objs = make()
        warm(read_a, objs)
        cls = type(objs[0])
        cls.__getattribute__ = lambda self, name: 9 if name == "a" else object.__getattribute__(self, name)
        self.assertEqual(read_a(objs), sum(i * 10 for i in range(K)) + 9)

    def test_a_receiver_on_the_stack(self):
        objs = make()
        for i, o in enumerate(objs):
            o.peer = objs[(i + 1) % K]
        want = [objs[(i + 1) % K].a for i in range(K)]
        self.assertEqual(warm(read_chain, objs), want)
        objs[0].a = -5
        want[K - 1] = -5
        self.assertEqual(read_chain(objs), want)


class ClassValues(unittest.TestCase):
    def test_tuples_and_scalars(self):
        objs = make()
        self.assertEqual(warm(read_tag, objs), [("t", i) for i in range(K)])
        self.assertEqual(warm(read_num, objs), sum(range(K)))
        got = warm(read_values, objs)
        self.assertEqual(got, [(b"b%d" % i, frozenset((i,)), 1 << (70 + i)) for i in range(K)])
        for o, (blob, fs, big) in zip(objs, got):
            self.assertIs(blob, type(o).blob)
            self.assertIs(fs, type(o).fs)

    def test_an_instance_shadows_its_class(self):
        objs = make()
        warm(read_tag, objs)
        warm(read_num, objs)
        objs[8].tag = "mine"
        objs[8].num = 1000
        want = [("t", i) for i in range(K)]
        want[8] = "mine"
        self.assertEqual(read_tag(objs), want)
        self.assertEqual(read_num(objs), sum(range(K)) - 8 + 1000)
        del objs[8].tag
        del objs[8].num
        self.assertEqual(read_tag(objs), [("t", i) for i in range(K)])
        self.assertEqual(read_num(objs), sum(range(K)))

    def test_a_class_value_replaced_or_removed(self):
        objs = make()
        warm(read_tag, objs)
        cls = type(objs[2])
        cls.tag = ("new",)
        want = [("t", i) for i in range(K)]
        want[2] = ("new",)
        self.assertEqual(read_tag(objs), want)
        cls.tag = property(lambda self: "prop")
        want[2] = "prop"
        self.assertEqual(read_tag(objs), want)
        del cls.tag
        with self.assertRaises(AttributeError):
            read_tag(objs)

    def test_a_value_inherited_from_a_changing_base(self):
        class Base:
            tag = ("base",)

        objs = [type("D%d" % i, (Base,), {})() for i in range(K)]
        self.assertEqual(warm(read_tag, objs), [("base",)] * K)
        Base.tag = ("again",)
        self.assertEqual(read_tag(objs), [("again",)] * K)
        type(objs[3]).tag = ("own",)
        want = [("again",)] * K
        want[3] = ("own",)
        self.assertEqual(read_tag(objs), want)

    def test_some_instances_of_a_class_shadow_its_value(self):
        # Two instances a class: every other one holds its own entry.
        objs = make() + [type(o)() for o in make()]
        for i, o in enumerate(objs):
            o.a = i
        for o in objs[::2]:
            o.tag = "own"
            o.num = -1
        want_tag = ["own" if i % 2 == 0 else ("t", i % K) for i in range(2 * K)]
        want_num = sum(-1 if i % 2 == 0 else i % K for i in range(2 * K))
        self.assertEqual(warm(read_tag, objs), want_tag)
        self.assertEqual(warm(read_num, objs), want_num)
        for o in objs[::2]:
            del o.tag
        self.assertEqual(read_tag(objs), [("t", i % K) for i in range(2 * K)])

    def test_wrapped_and_bound_class_values(self):
        def plain(*args):
            return ("plain", len(args))

        class Descr:
            def __get__(self, obj, cls):
                return ("descr", type(obj).__name__)

        held = Descr()
        objs = []
        for i in range(K):
            ns = {"tag": staticmethod(plain) if i % 3 == 0 else classmethod(plain) if i % 3 == 1 else len}
            objs.append(type("W%d" % i, (), ns)())

        def call_tag(objs):
            return [o.tag("abc") for o in objs]

        want = [("plain", 1) if i % 3 == 0 else ("plain", 2) if i % 3 == 1 else 3 for i in range(K)]
        self.assertEqual(warm(call_tag, objs), want)
        self.assertEqual(warm(read_tag, objs)[0], plain)
        self.assertIs(read_tag(objs)[2], len)
        # A class value that is a descriptor is never read as itself.
        for o in objs:
            type(o).tag = held
        self.assertEqual(warm(read_tag, objs), [("descr", "W%d" % i) for i in range(K)])
        for o in objs:
            type(o).tag = ("t",)
        self.assertEqual(warm(read_tag, objs), [("t",)] * K)
        type(objs[5]).tag = held
        want = [("t",)] * K
        want[5] = ("descr", "W5")
        self.assertEqual(read_tag(objs), want)

    def test_a_data_descriptor_added_to_a_base(self):
        class Base:
            tag = ("base",)

        objs = [type("E%d" % i, (Base,), {})() for i in range(K)]
        objs[4].__dict__["tag"] = "own"
        want = [("base",)] * K
        want[4] = "own"
        self.assertEqual(warm(read_tag, objs), want)
        Base.tag = property(lambda self: "data")
        self.assertEqual(read_tag(objs), ["data"] * K)
        del Base.tag
        with self.assertRaises(AttributeError):
            read_tag(objs)
        Base.tag = ("back",)
        want = [("back",)] * K
        want[4] = "own"
        self.assertEqual(warm(read_tag, objs), want)

    def test_loops_over_each_class_tuple(self):
        # The loop over a class's own tuple ends with the tuple alive; one
        # over a temporary tuple ends with it.
        objs = make()
        finalized = []

        class Item:
            def __init__(self, i):
                self.i = i

            def __del__(self):
                finalized.append(self.i)

        def walk(objs):
            total = 0
            for o in objs:
                for part in o.tag:
                    total += len(str(part))
            return total

        def first(objs):
            out = []
            for o in objs:
                for part in o.tag:
                    out.append(part)
                    break
            return out

        def temporaries(objs):
            seen = 0
            for o in objs:
                for item in (Item(o.num), Item(-o.num)):
                    seen += item.i
            return seen

        self.assertEqual(warm(walk, objs), sum(1 + len(str(i)) for i in range(K)))
        self.assertEqual(warm(first, objs), ["t"] * K)
        self.assertEqual(temporaries(objs), 0)
        import gc
        gc.collect()
        self.assertEqual(sorted(finalized), sorted([i for i in range(K)] + [-i for i in range(K)]))
        for o in objs:
            self.assertEqual(o.tag, ("t", type(o).num))

    def test_syntax_tree_fields(self):
        import ast

        tree = ast.parse("def f(a, b=2):\n    x = a + b * 3\n    return [i for i in range(x)] if x else {'k': (a, b)}\n")
        nodes = list(ast.walk(tree))
        self.assertGreater(len({type(n) for n in nodes}), 8)

        def fields(nodes):
            return [n._fields for n in nodes]

        got = warm(fields, nodes)
        self.assertEqual(got, [type(n)._fields for n in nodes])


class Slots(unittest.TestCase):
    def make(self):
        class Base:
            __slots__ = ("x", "y")

        objs = []
        for i in range(K):
            cls = type("S%d" % i, (Base,), {"__slots__": ("z",) if i % 2 else ()})
            o = cls()
            o.x = i
            objs.append(o)
        return objs

    def test_members_read_and_stored(self):
        objs = self.make()
        self.assertEqual(warm(read_x, objs), list(range(K)))
        warm(store_x, objs, 7)
        self.assertEqual(read_x(objs), [7] * K)
        objs[4].x = "s"
        self.assertEqual(read_x(objs)[4], "s")

    def test_an_unset_member_raises(self):
        objs = self.make()
        warm(read_x, objs)
        del objs[10].x
        with self.assertRaises(AttributeError):
            read_x(objs)
        store_x(objs, 3)
        self.assertEqual(read_x(objs), [3] * K)

    def test_a_class_value_over_the_member(self):
        objs = self.make()
        warm(read_x, objs)
        warm(store_x, objs, 1)
        type(objs[6]).x = property(lambda self: "over", lambda self, v: seen.append(v))
        seen = []
        want = [1] * K
        want[6] = "over"
        self.assertEqual(read_x(objs), want)
        store_x(objs, 2)
        self.assertEqual(seen, [2])
        del type(objs[6]).x
        want = [2] * K
        want[6] = 1
        self.assertEqual(read_x(objs), want)


class Methods(unittest.TestCase):
    def make(self, own):
        class Base:
            def m(self):
                return ("base", self.a)

            def m1(self, x):
                return self.a + x

        objs = []
        for i in range(K):
            ns = {}
            if own:
                exec("def m(self):\n    return (%d, self.a)\ndef m1(self, x):\n    return self.a * x + %d\n" % (i, i), ns)
                ns = {k: ns[k] for k in ("m", "m1")}
            cls = type("M%d" % i, (Base,), ns)
            o = cls()
            o.a = i
            objs.append(o)
        return objs

    def test_inherited_and_own_methods(self):
        objs = self.make(False)
        self.assertEqual(warm(call_m, objs), [("base", i) for i in range(K)])
        self.assertEqual(warm(call_m1, objs, 2), sum(range(K)) + 2 * K)
        objs = self.make(True)
        self.assertEqual(warm(call_m, objs), [(i, i) for i in range(K)])
        self.assertEqual(warm(call_m1, objs, 2), sum(i * 2 + i for i in range(K)))

    def test_an_instance_shadows_a_method(self):
        objs = self.make(True)
        warm(call_m, objs)
        objs[3].m = lambda: "own"
        want = [(i, i) for i in range(K)]
        want[3] = "own"
        self.assertEqual(call_m(objs), want)
        del objs[3].m
        want[3] = (3, 3)
        self.assertEqual(call_m(objs), want)

    def test_a_method_replaced_or_removed(self):
        objs = self.make(True)
        warm(call_m, objs)
        cls = type(objs[5])
        cls.m = lambda self: "patched"
        want = [(i, i) for i in range(K)]
        want[5] = "patched"
        self.assertEqual(call_m(objs), want)
        del cls.m
        want[5] = ("base", 5)
        self.assertEqual(call_m(objs), want)
        cls.m = staticmethod(lambda: "static")
        want[5] = "static"
        self.assertEqual(call_m(objs), want)
        cls.m = classmethod(lambda c: c.__name__)
        want[5] = "M5"
        self.assertEqual(call_m(objs), want)

    def test_a_base_method_replaced(self):
        objs = self.make(False)
        warm(call_m, objs)
        type(objs[0]).__mro__[1].m = lambda self: "new base"
        self.assertEqual(call_m(objs), ["new base"] * K)

    def test_a_missing_method_raises(self):
        objs = self.make(True)
        warm(call_m, objs)
        objs.append(object())
        with self.assertRaises(AttributeError):
            call_m(objs)


class Properties(unittest.TestCase):
    def make(self, body):
        ns = {}
        exec("class Base:\n    @property\n    def p(self):\n" + body, ns)
        objs = []
        for i in range(K):
            o = type("P%d" % i, (ns["Base"],), {})()
            o.a = i
            objs.append(o)
        return objs

    def test_a_leaf_getter(self):
        objs = self.make("        return self.a + 1\n")
        self.assertEqual(warm(read_p, objs), [i + 1 for i in range(K)])
        objs[2].a = 50
        self.assertEqual(read_p(objs)[2], 51)

    def test_a_getter_that_calls(self):
        objs = self.make("        return len(str(self.a)) + sum([self.a])\n")
        self.assertEqual(warm(read_p, objs), [len(str(i)) + i for i in range(K)])

    def test_a_getter_that_raises(self):
        objs = self.make("        return self.missing\n")
        for _ in range(ROUNDS):
            with self.assertRaises(AttributeError):
                read_p(objs)
        type(objs[0]).__getattr__ = lambda self, name: "fallback"
        for o in objs[1:]:
            o.missing = 1
        self.assertEqual(read_p(objs), ["fallback"] + [1] * (K - 1))

    def test_an_instance_entry_does_not_shadow_a_property(self):
        objs = self.make("        return self.a\n")
        warm(read_p, objs)
        objs[1].__dict__["p"] = "entry"
        self.assertEqual(read_p(objs), list(range(K)))
        del type(objs[1]).__mro__[1].p
        with self.assertRaises(AttributeError):
            read_p(objs)

    def test_a_subclass_overrides_the_property(self):
        objs = self.make("        return self.a\n")
        warm(read_p, objs)
        type(objs[4]).p = property(lambda self: "sub")
        type(objs[5]).p = "plain"
        want = list(range(K))
        want[4] = "sub"
        want[5] = "plain"
        self.assertEqual(read_p(objs), want)


class Stores(unittest.TestCase):
    def test_stores_reach_each_instance(self):
        objs = make()
        warm(store_a, objs, 5)
        self.assertEqual([o.a for o in objs], [5] * K)
        self.assertEqual([vars(o)["a"] for o in objs], [5] * K)
        warm(store_new, objs, "n")
        self.assertEqual([o.fresh for o in objs], ["n"] * K)
        self.assertEqual([list(vars(o)) for o in objs], [["a", "b", "fresh"]] * K)

    def test_a_new_instance_gets_its_attributes_in_order(self):
        objs = make()
        warm(store_new, objs, 1)
        fresh = [type(o)() for o in objs]
        store_new(fresh, 2)
        store_a(fresh, 3)
        self.assertEqual([list(vars(o).items()) for o in fresh], [[("fresh", 2), ("a", 3)]] * K)

    def test_a_setter_installed_late(self):
        objs = make()
        warm(store_a, objs, 5)
        seen = []
        cls = type(objs[3])
        cls.a = property(lambda self: "p", lambda self, v: seen.append(v))
        store_a(objs, 6)
        self.assertEqual(seen, [6])
        self.assertEqual(vars(objs[3])["a"], 5)
        self.assertEqual([o.a for o in objs], [6, 6, 6, "p"] + [6] * (K - 4))
        del cls.a
        store_a(objs, 7)
        self.assertEqual([o.a for o in objs], [7] * K)

    def test_a_read_only_property_refuses(self):
        objs = make()
        warm(store_a, objs, 5)
        type(objs[K - 1]).a = property(lambda self: 0)
        with self.assertRaises(AttributeError):
            store_a(objs, 6)
        self.assertEqual([vars(o)["a"] for o in objs], [6] * (K - 1) + [5])

    def test_setattr_installed_late(self):
        objs = make()
        warm(store_a, objs, 5)
        seen = []

        def hook(self, name, value):
            seen.append((name, value))
            object.__setattr__(self, name, value * 2)

        type(objs[2]).__setattr__ = hook
        store_a(objs, 4)
        self.assertEqual(seen, [("a", 4)])
        self.assertEqual([o.a for o in objs], [4, 4, 8] + [4] * (K - 3))
        del type(objs[2]).__setattr__
        store_a(objs, 1)
        self.assertEqual([o.a for o in objs], [1] * K)

    def test_a_replaced_dict_takes_the_store(self):
        objs = make()
        warm(store_a, objs, 5)
        objs[4].__dict__ = {"z": 0}
        view = vars(objs[5])
        store_a(objs, 9)
        self.assertEqual(vars(objs[4]), {"z": 0, "a": 9})
        self.assertEqual(view["a"], 9)
        self.assertEqual([o.a for o in objs], [9] * K)

    def test_finalizers_run_as_values_are_replaced(self):
        log = []

        class Loud:
            def __init__(self, n):
                self.n = n

            def __del__(self):
                log.append(self.n)

        objs = make()
        warm(store_a, objs, 0)
        for i, o in enumerate(objs):
            o.a = Loud(i)
        store_a(objs, None)
        self.assertEqual(log, list(range(K)))

    def test_a_reassigned_class(self):
        objs = make()
        warm(store_a, objs, 5)

        class Slotted:
            __slots__ = ("a", "__dict__")

        class Plain:
            pass

        o = objs[0]
        o.__class__ = Plain
        store_a(objs, 8)
        self.assertEqual(vars(o)["a"], 8)
        s = Slotted()
        store_a(objs + [s], 9)
        self.assertEqual(s.a, 9)
        self.assertNotIn("a", vars(s))


class MixedSites(unittest.TestCase):
    def test_one_site_reads_every_kind(self):
        class WithProp:
            @property
            def a(self):
                return "prop"

        class WithSlot:
            __slots__ = ("a",)

        class WithClassValue:
            a = ("cv",)

        class WithHook:
            def __getattr__(self, name):
                return "hook"

        objs = make()
        s = WithSlot()
        s.a = "slot"
        mixed = objs + [WithProp(), s, WithClassValue(), WithHook()]

        def read(objs):
            return [o.a for o in objs]

        want = [i * 10 for i in range(K)] + ["prop", "slot", ("cv",), "hook"]
        self.assertEqual(warm(read, mixed), want)
        self.assertEqual(warm(read, list(reversed(mixed))), list(reversed(want)))

    def test_one_site_calls_every_kind(self):
        class Plain:
            def m(self):
                return "plain"

        class Static:
            @staticmethod
            def m():
                return "static"

        class Cls:
            @classmethod
            def m(cls):
                return cls.__name__

        class Held:
            def __init__(self):
                self.m = lambda: "held"

        class Slot:
            __slots__ = ("m",)

            def __init__(self):
                self.m = lambda: "slot"

        class Hook:
            def __getattr__(self, name):
                return lambda: "hook"

        subs = [type("Q%d" % i, (Plain,), {})() for i in range(K)]
        mixed = subs + [Static(), Cls(), Held(), Slot(), Hook(), [].copy and Plain()]
        want = ["plain"] * K + ["static", "Cls", "held", "slot", "hook", "plain"]
        self.assertEqual(warm(call_m, mixed), want)

    def test_builtin_receivers_among_instances(self):
        class A:
            real = "a"

        class B:
            def __init__(self):
                self.real = "b"

        subs = [type("R%d" % i, (A,), {})() for i in range(K)]
        mixed = subs + [B(), 3, 2.5, True, 1j]

        def read(objs):
            return [o.real for o in objs]

        self.assertEqual(warm(read, mixed), ["a"] * K + ["b", 3, 2.5, 1, 0.0])


if __name__ == "__main__":
    unittest.main()
