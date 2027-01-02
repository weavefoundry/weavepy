"""getattr, hasattr and setattr with names that change from call to call.

A serializer reads each of a class's fields in turn, so one call meets
methods, properties, descriptors and plain values.  What each of them runs,
returns and raises is compared with what ``obj.name`` does, and classes change
between the calls.
"""

import gc
import unittest
import weakref

ROUNDS = 1500


def get(obj, name):
    return getattr(obj, name)


def get_or(obj, name, default):
    return getattr(obj, name, default)


def has(obj, name):
    return hasattr(obj, name)


def put(obj, name, value):
    setattr(obj, name, value)


def all_get(obj, names, n=ROUNDS):
    out = None
    for _ in range(n):
        out = [getattr(obj, name) for name in names]
    return out


def all_get_or(obj, names, default, n=ROUNDS):
    out = None
    for _ in range(n):
        out = []
        for name in names:
            out.append(getattr(obj, name, default))
    return out


def all_has(obj, names, n=ROUNDS):
    out = None
    for _ in range(n):
        out = []
        for name in names:
            out.append(hasattr(obj, name))
    return out


def all_put(obj, names, values, n=ROUNDS):
    for _ in range(n):
        for name, value in zip(names, values):
            setattr(obj, name, value)


class Value:
    def __init__(self, tag):
        self.tag = tag


class Getter:
    """Has a __get__ only."""

    def __init__(self, tag):
        self.tag = tag

    def __get__(self, obj, owner=None):
        if obj is None:
            return self
        return (self.tag, obj, owner)


class Field:
    """Has a __get__ and a __set__."""

    def __init__(self, name):
        self.name = "_" + name

    def __get__(self, obj, owner=None):
        if obj is None:
            return self
        try:
            return obj.__dict__[self.name]
        except KeyError:
            raise AttributeError("unset " + self.name) from None

    def __set__(self, obj, value):
        if value is None:
            raise ValueError("no value")
        obj.__dict__[self.name] = [value]


SHARED = Value("shared")


def make():
    class Model:
        number = 7
        text = "text"
        items = [1, 2]
        value = SHARED
        kind = Value
        getter = Getter("g")
        field = Field("field")
        other = Field("other")

        def __init__(self):
            self.own = Value("own")

        def method(self, x=0):
            return (self, x)

        @classmethod
        def build(cls):
            return cls

        @staticmethod
        def helper():
            return "helped"

        @property
        def prop(self):
            return self.own

        @prop.setter
        def prop(self, value):
            self.own = value

        @property
        def loud(self):
            return [self.own.tag, len(self.text)]

        @loud.setter
        def loud(self, value):
            if value == "bad":
                raise KeyError(value)
            self.own = Value(value)

        @property
        def unset(self):
            return self._never

        @property
        def broken(self):
            raise ZeroDivisionError("broken")

    return Model


class Reads(unittest.TestCase):
    def test_every_kind(self):
        M = make()
        m = M()
        put(m, "field", 3)
        names = ["method", "build", "helper", "number", "text", "items", "value",
                 "kind", "getter", "field", "prop", "loud", "own"]
        r = dict(zip(names, all_get(m, names)))
        self.assertEqual(r["method"], m.method)
        self.assertIs(r["method"].__self__, m)
        self.assertEqual(r["method"](4), (m, 4))
        self.assertIs(r["build"](), M)
        self.assertIs(r["build"].__self__, M)
        self.assertIs(r["helper"], M.helper)
        self.assertEqual(r["helper"](), "helped")
        self.assertEqual(r["number"], 7)
        self.assertEqual(r["text"], "text")
        self.assertIs(r["items"], M.items)
        self.assertIs(r["value"], SHARED)
        self.assertIs(r["kind"], Value)
        self.assertEqual(r["getter"], ("g", m, M))
        self.assertEqual(r["field"], [3])
        self.assertIs(r["prop"], m.own)
        self.assertEqual(r["loud"], ["own", 4])
        self.assertIs(r["own"], m.own)
        self.assertEqual(all_get_or(m, names, None)[3:8], [7, "text", M.items, SHARED, Value])
        self.assertEqual(all_has(m, names), [True] * len(names))

    def test_a_subclass_and_its_base(self):
        M = make()

        class Sub(M):
            number = 8

            def method(self):
                return "sub"

        for _ in range(ROUNDS):
            for obj, n, res in ((M(), 7, None), (Sub(), 8, "sub")):
                self.assertEqual(get(obj, "number"), n)
                r = get(obj, "method")()
                self.assertEqual(r, res if res else (obj, 0))
                self.assertIs(get(obj, "build")(), type(obj))
                self.assertIs(get(obj, "getter")[2], type(obj))

    def test_misses_and_errors(self):
        m = make()()
        default = Value("default")
        names = ["unset", "other", "nothing", "own"]
        r = all_get_or(m, names, default)
        self.assertIs(r[0], default)
        self.assertIs(r[1], default)
        self.assertIs(r[2], default)
        self.assertIs(r[3], m.own)
        self.assertEqual(all_has(m, names), [False, False, False, True])
        for _ in range(ROUNDS):
            for name, message in (("unset", "_never"), ("other", "unset _other")):
                with self.assertRaisesRegex(AttributeError, message) as cm:
                    get(m, name)
                self.assertIs(cm.exception.obj, m)
            with self.assertRaisesRegex(ZeroDivisionError, "broken"):
                get(m, "broken")
            with self.assertRaisesRegex(ZeroDivisionError, "broken"):
                get_or(m, "broken", None)
            with self.assertRaisesRegex(ZeroDivisionError, "broken"):
                has(m, "broken")

    def test_the_error_names_the_attribute(self):
        class C:
            @property
            def p(self):
                raise AttributeError("bare")

            d = Field("d")

        c = C()
        for _ in range(ROUNDS):
            for name in ("p", "d"):
                try:
                    getattr(c, name)
                except AttributeError as e:
                    seen = (e.name, e.obj)
                self.assertEqual(seen, (name, c))

    def test_instance_values_come_before_plain_ones(self):
        M = make()
        names = ["method", "number", "getter", "prop", "helper", "value"]
        for i in range(ROUNDS):
            m = M()
            if i % 2:
                # (The property is a data descriptor; the rest are not.)
                for name in names:
                    if name != "prop":
                        setattr(m, name, name + "!")
                m.__dict__["prop"] = "hidden"
            got = [getattr(m, name) for name in names]
            if i % 2:
                self.assertEqual(got, ["method!", "number!", "getter!", m.own, "helper!", "value!"])
            else:
                self.assertEqual(got[:4], [m.method, 7, ("g", m, M), m.own])
                self.assertIs(got[5], SHARED)

    def test_instances_with_many_names(self):
        class C:
            late = "class"

        a = [C() for _ in range(4)]
        for i in range(12):
            setattr(a[1], "n%d" % i, i)
        for _ in range(ROUNDS):
            self.assertEqual([getattr(x, "late") for x in a], ["class"] * 4)
        a[1].late = "own"
        for _ in range(ROUNDS):
            self.assertEqual([getattr(x, "late") for x in a], ["class", "own", "class", "class"])
        del a[1].late
        self.assertEqual([get(x, "late") for x in a], ["class"] * 4)
        a[2].__dict__["late"] = "dict"
        for _ in range(ROUNDS):
            self.assertEqual([getattr(x, "late") for x in a], ["class", "class", "dict", "class"])

    def test_the_class_changes(self):
        M = make()
        m = M()
        put(m, "field", 1)
        names = ["method", "number", "prop", "field", "getter"]
        all_get(m, names)
        M.number = "new"
        self.assertEqual(get(m, "number"), "new")
        M.method = lambda self: "patched"
        self.assertEqual(get(m, "method")(), "patched")
        M.prop = 5
        self.assertEqual(get(m, "prop"), 5)
        all_get(m, names)
        M.prop = property(lambda self: 6)
        self.assertEqual(get(m, "prop"), 6)
        M.number = Getter("n")
        self.assertEqual(get(m, "number"), ("n", m, M))
        del M.getter
        self.assertFalse(has(m, "getter"))
        with self.assertRaises(AttributeError):
            get(m, "getter")

    def test_a_values_class_becomes_a_descriptor(self):
        class V:
            pass

        class C:
            v = V()

        c = C()
        for _ in range(ROUNDS):
            self.assertIs(getattr(c, "v"), C.__dict__["v"])
        V.__get__ = lambda self, obj, owner=None: "got"
        self.assertEqual(get(c, "v"), "got")
        for _ in range(ROUNDS):
            self.assertEqual(getattr(c, "v"), "got")
        c.__dict__["v"] = "own"
        self.assertEqual(get(c, "v"), "own")
        V.__set__ = lambda self, obj, value: None
        self.assertEqual(get(c, "v"), "got")
        del V.__get__, V.__set__
        self.assertEqual(get(c, "v"), "own")

    def test_a_properties_functions_change(self):
        class C:
            p = property(lambda self: 1)

        c = C()
        for _ in range(ROUNDS):
            self.assertEqual(getattr(c, "p"), 1)
        C.__dict__["p"].__init__(lambda self: 2, lambda self, v: seen.append(v))
        seen = []
        self.assertEqual(get(c, "p"), 2)
        put(c, "p", "stored")
        self.assertEqual(seen, ["stored"])

    def test_classes(self):
        class Meta(type):
            @property
            def shown(cls):
                return cls.__name__

        class C(metaclass=Meta):
            x = 1

            def f(self):
                pass

        M = make()
        for _ in range(ROUNDS):
            got = [getattr(M, n) for n in ("method", "number", "build", "helper", "value")]
            self.assertEqual([getattr(C, n) for n in ("shown", "x", "f")], ["C", 1, C.f])
        self.assertIs(got[0], M.method)
        self.assertEqual(got[1], 7)
        self.assertEqual(got[2], M.build)
        self.assertIs(got[4], SHARED)
        self.assertEqual(all_has(M, ["method", "nothing", "own"]), [True, False, False])
        self.assertEqual(all_get_or(M, ["nothing", "number"], None), [None, 7])


class Hooks(unittest.TestCase):
    def test_getattr_hook(self):
        class C:
            def __init__(self):
                self.own = "own"

            def __getattr__(self, name):
                if name.startswith("no"):
                    raise AttributeError(name)
                return [self.own, name]

            @property
            def p(self):
                return self.nothing

            d = Field("d")
            plain = 3

        c = C()
        names = ["own", "a", "b", "p", "d", "plain", "nope"]
        for _ in range(ROUNDS):
            got = [getattr(c, n, "default") for n in names]
            self.assertEqual(got, ["own", ["own", "a"], ["own", "b"], ["own", "p"],
                                   ["own", "d"], 3, "default"])
            self.assertEqual([hasattr(c, n) for n in names], [True] * 6 + [False])
            self.assertEqual([getattr(c, n) for n in names[:6]], got[:6])
            with self.assertRaises(AttributeError) as cm:
                get(c, "nope")
            self.assertEqual((cm.exception.name, cm.exception.obj), ("nope", c))

    def test_getattribute(self):
        class C:
            x = 1

            def __getattribute__(self, name):
                if name == "gone":
                    raise AttributeError(name)
                return "all " + name

        c = C()
        for _ in range(ROUNDS):
            self.assertEqual([getattr(c, n) for n in ("x", "y")], ["all x", "all y"])
            self.assertEqual(getattr(c, "gone", 0), 0)
            self.assertIs(hasattr(c, "gone"), False)

    def test_setattr_hook(self):
        log = []

        class C:
            p = property(lambda self: 1)

            def __setattr__(self, name, value):
                if value == "bad":
                    raise TypeError(name)
                log.append((name, value))
                object.__setattr__(self, "_" + name, value)
                return "ignored"

        c = C()
        for i in range(ROUNDS):
            for name in ("a", "b", "p"):
                self.assertIsNone(setattr(c, name, i))
            with self.assertRaisesRegex(TypeError, "a"):
                put(c, "a", "bad")
        self.assertEqual(len(log), 3 * ROUNDS)
        self.assertEqual((c._a, c._b, c._p), (ROUNDS - 1,) * 3)


class Stores(unittest.TestCase):
    def test_setters(self):
        M = make()
        m = M()
        v = Value("v")
        names = ["prop", "loud", "field", "free"]
        all_put(m, names, [v, "loud", v, v])
        self.assertEqual(m.own.tag, "loud")
        self.assertEqual(m.field, [v])
        self.assertIs(m.free, v)
        for _ in range(ROUNDS):
            self.assertIsNone(setattr(m, "prop", v))
            self.assertIs(m.own, v)
            with self.assertRaisesRegex(KeyError, "bad"):
                put(m, "loud", "bad")
            with self.assertRaisesRegex(ValueError, "no value"):
                put(m, "field", None)
        self.assertEqual(m.field, [v])

    def test_read_only(self):
        class C:
            p = property(lambda self: 1)
            g = Getter("g")

        c = C()
        for _ in range(ROUNDS):
            with self.assertRaises(AttributeError):
                put(c, "p", 1)
            put(c, "g", "own")
        self.assertEqual(get(c, "g"), "own")

    def test_a_descriptor_that_only_sets(self):
        class Setter:
            def __set__(self, obj, value):
                obj.__dict__["s"] = (value,)

        class C:
            s = Setter()

        c = C()
        for i in range(ROUNDS):
            put(c, "s", i)
            self.assertEqual(getattr(c, "s"), (i,))
        self.assertIs(get(C(), "s"), C.__dict__["s"])


class Lifetimes(unittest.TestCase):
    def test_nothing_is_kept(self):
        dead = []

        class Item:
            def __init__(self, tag):
                self.tag = tag

            def __del__(self):
                dead.append(self.tag)

        class C:
            d = Field("d")

            def __init__(self):
                self._p = None

            @property
            def p(self):
                return Item("p")

            @p.setter
            def p(self, value):
                self._p = value

            @property
            def u(self):
                raise AttributeError("u")

        c = C()

        def run(n):
            for _ in range(n):
                for name in ("p", "u"):
                    getattr(c, name, None)
                    hasattr(c, name)
                    getattr(c, name, Item("default"))

        run(ROUNDS)
        gc.collect()
        self.assertEqual(dead.count("p"), 3 * ROUNDS)
        self.assertEqual(dead.count("default"), 2 * ROUNDS)
        for i in range(ROUNDS):
            setattr(c, "p", Item(i))
            setattr(c, "d", Item(i))
        c._p = None
        c.__dict__.clear()
        gc.collect()
        self.assertEqual(len(dead), 7 * ROUNDS)
        r = weakref.ref(c)
        del c, run
        gc.collect()
        self.assertIsNone(r())

    def test_classes_go(self):
        refs = []
        for i in range(40):
            M = make()
            m = M()
            all_get(m, ["method", "value", "prop", "getter"], 30)
            all_put(m, ["prop"], [1], 30)
            refs.append(weakref.ref(M))
        del M, m
        gc.collect()
        self.assertEqual([r for r in refs if r() is not None], [])

    def test_the_object_goes_during_the_call(self):
        class C:
            @property
            def p(self):
                box.clear()
                gc.collect()
                return self.x

        for i in range(ROUNDS // 10):
            box = [C()]
            box[0].x = i
            self.assertEqual(getattr(box[0], "p"), i)
            box = [C()]
            self.assertEqual(getattr(box[0], "p", "none"), "none")

    def test_the_class_changes_in_its_own_getter(self):
        class C:
            @property
            def p(self):
                type(self).p = 5
                return "last"

        for _ in range(60):
            c = C()
            saved = C.__dict__["p"]
            self.assertEqual(get(c, "p"), "last")
            self.assertEqual(get(c, "p"), 5)
            C.p = saved

    def test_recursion(self):
        class C:
            depth = 0

            @property
            def p(self):
                if self.depth == 0:
                    return 0
                self.depth -= 1
                return 1 + getattr(self, "p")

            @property
            def endless(self):
                return getattr(self, "endless")

        c = C()
        for _ in range(100):
            c.depth = 50
            self.assertEqual(get(c, "p"), 50)
        with self.assertRaises(RecursionError):
            get(c, "endless")
        with self.assertRaises(RecursionError):
            has(c, "endless")

    def test_generators_and_defaults(self):
        class C:
            @property
            def gen(self):
                yield 1
                yield self

            def two(self, extra="extra"):
                return extra

            both = property(two)

            @property
            def star(*args):
                return args

        c = C()
        for _ in range(ROUNDS):
            self.assertEqual(list(getattr(c, "gen")), [1, c])
            self.assertEqual(getattr(c, "both"), "extra")
            self.assertEqual(getattr(c, "star", None), (c,))


if __name__ == "__main__":
    unittest.main()
