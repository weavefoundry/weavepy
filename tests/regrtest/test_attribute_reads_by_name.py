"""getattr, hasattr, setattr, and operator.attrgetter by awkward names.

Names of up to 24 characters, ``__class__``, ``__dict__``, plain class-level
dunders, methods with dunder names, and properties are remembered for a class;
each case changes something after the answers were remembered.
"""

import functools
import operator
import unittest

N = 600


class Plain:
    __visit_name__ = "plain"
    __slots_like__ = ("a",)
    limit = 3

    def __init__(self):
        self._sa_instance_state = 1
        self.a_name_of_exactly_24_chr = 2
        self.a_name_of_exactly_25_char = 3
        self.a_name_of_exactly_24_chs = 4
        self.a_name_0123_exactly_24_chr = 5

    def __clause_element__(self):
        return "clause"

    @property
    def state(self):
        return self._sa_instance_state

    @property
    def fails(self):
        return self.not_there


class Slotted:
    __slots__ = ("_sa_instance_state", "b")


class Both:
    __slots__ = ("x", "__dict__")


class Mapping(dict):
    pass


class OwnClass:
    __class__ = property(lambda self: int)


class OwnDict:
    @property
    def __dict__(self):
        return {"own": 1}


class Hooked:
    def __getattribute__(self, name):
        return "hooked " + name


class Fallback:
    def __getattr__(self, name):
        return "fallback " + name


def read(objs, name, times=N):
    """What each way of reading ``name`` off ``objs`` answers, last."""
    getter = operator.attrgetter(name)
    out = None
    for _ in range(times):
        out = []
        for o in objs:
            if hasattr(o, name):
                out.append((getattr(o, name), getter(o), getattr(o, name, None)))
            else:
                out.append(getattr(o, name, "none"))
    return out


class ByName(unittest.TestCase):
    def test_long_names(self):
        p = Plain()
        for name, want in (
            ("_sa_instance_state", 1),
            ("a_name_of_exactly_24_chr", 2),
            ("a_name_of_exactly_25_char", 3),
            ("a_name_of_exactly_24_chs", 4),
            ("a_name_0123_exactly_24_chr", 5),
        ):
            self.assertEqual(read([p], name), [(want,) * 3])
        self.assertEqual(read([p], "a_name_0f_exactly_24_chr"), ["none"])
        for i in range(N):
            setattr(p, "a_name_of_exactly_24_chr", i)
            setattr(p, "a_name_of_exactly_24_chs", -i)
        self.assertEqual(p.a_name_of_exactly_24_chr, N - 1)
        self.assertEqual(p.a_name_of_exactly_24_chs, 1 - N)
        self.assertEqual(p.a_name_of_exactly_25_char, 3)
        s = Slotted()
        self.assertEqual(read([s], "_sa_instance_state"), ["none"])
        s._sa_instance_state = 7
        self.assertEqual(read([s], "_sa_instance_state"), [(7, 7, 7)])
        with self.assertRaises(AttributeError):
            operator.attrgetter("b")(s)

    def test_dict(self):
        p, b, m = Plain(), Both(), Mapping(k=1)
        m.attr = 2
        for o in (p, b, m):
            ((x, y, z),) = read([o], "__dict__")
            self.assertIs(x, o.__dict__)
            self.assertIs(y, x)
            self.assertIs(z, x)
        self.assertEqual(m.__dict__, {"attr": 2})
        self.assertEqual(read([Slotted()], "__dict__"), ["none"])
        self.assertEqual(read([OwnDict()], "__dict__"), [({"own": 1},) * 3])
        d = {"limit": 9}
        p.__dict__ = d
        self.assertIs(operator.attrgetter("__dict__")(p), d)
        getattr(p, "__dict__")["fresh"] = 1
        self.assertEqual(p.fresh, 1)
        # A stored name can't hide the descriptor.
        d["__dict__"] = "no"
        self.assertIs(getattr(p, "__dict__"), d)
        self.assertEqual(
            read([Hooked()], "__dict__"), [("hooked __dict__",) * 3]
        )

    def test_class(self):
        p = Plain()
        self.assertEqual(read([p], "__class__"), [(Plain,) * 3])
        self.assertEqual(read([OwnClass()], "__class__"), [(int,) * 3])
        self.assertEqual(
            read([Hooked()], "__class__"), [("hooked __class__",) * 3]
        )

        class Other(Plain):
            pass

        p.__class__ = Other
        self.assertEqual(read([p], "__class__"), [(Other,) * 3])

    def test_class_level_dunders(self):
        p = Plain()
        self.assertEqual(read([p], "__visit_name__"), [("plain",) * 3])
        self.assertEqual(read([p], "__slots_like__"), [(("a",),) * 3])
        self.assertEqual(read([p], "__module__"), [(__name__,) * 3])
        self.assertEqual(read([p], "__doc__"), [(None,) * 3])
        p.__visit_name__ = "own"
        self.assertEqual(read([p, Plain()], "__visit_name__"),
                         [("own",) * 3, ("plain",) * 3])

        class Sub(Plain):
            pass

        s = Sub()
        self.assertEqual(read([s], "__visit_name__"), [("plain",) * 3])
        Sub.__visit_name__ = "sub"
        self.assertEqual(read([s], "__visit_name__"), [("sub",) * 3])
        del Sub.__visit_name__
        self.assertEqual(read([s], "__visit_name__"), [("plain",) * 3])
        self.assertEqual(
            read([Fallback()], "__visit_name__"),
            [("fallback __visit_name__",) * 3],
        )

    def test_dunder_methods(self):
        class A:
            pass

        p, a = Plain(), A()
        for _ in range(N):
            self.assertTrue(hasattr(p, "__clause_element__"))
            self.assertFalse(hasattr(a, "__clause_element__"))
            self.assertFalse(hasattr(a, "__iter__"))
        self.assertEqual(getattr(p, "__clause_element__")(), "clause")
        self.assertEqual(operator.attrgetter("__init__")(p).__self__, p)
        A.__iter__ = lambda self: iter("ab")
        self.assertTrue(hasattr(a, "__iter__"))
        self.assertEqual(list(getattr(a, "__iter__")()), ["a", "b"])
        a.__clause_element__ = 5
        self.assertEqual(read([a], "__clause_element__"), [(5, 5, 5)])
        p.__clause_element__ = 6
        self.assertEqual(read([p], "__clause_element__"), [(6, 6, 6)])

    def test_properties(self):
        p = Plain()
        self.assertEqual(read([p], "state"), [(1, 1, 1)])
        p.__dict__["state"] = "hidden"
        self.assertEqual(read([p], "state"), [(1, 1, 1)])
        self.assertEqual(read([p], "fails"), ["none"])
        with self.assertRaises(AttributeError) as caught:
            operator.attrgetter("fails")(p)
        self.assertEqual(caught.exception.name, "not_there")

        class Sub(Plain):
            pass

        s = Sub()
        self.assertEqual(read([s], "state"), [(1, 1, 1)])
        Sub.state = property(lambda self: "new")
        self.assertEqual(read([s], "state"), [("new",) * 3])
        Sub.state = 4
        self.assertEqual(read([s], "state"), [(4, 4, 4)])

    def test_slots_and_methods(self):
        s = Slotted()
        s.b = 1
        p = Plain()
        self.assertEqual(read([s], "b"), [(1, 1, 1)])
        self.assertEqual(read([p], "limit"), [(3, 3, 3)])
        p.limit = 4
        self.assertEqual(read([p, Plain()], "limit"), [(4, 4, 4), (3, 3, 3)])
        self.assertEqual(operator.attrgetter("_sa_instance_state", "limit")(p),
                         (1, 4))
        self.assertEqual(operator.attrgetter("limit.real")(p), 4)


class OfClasses(unittest.TestCase):
    """Names read off classes, functions, and plain values."""

    def test_what_a_class_holds(self):
        class Base:
            __slots__ = ("slot", "__weakref__")

            def method(self): pass
            value = [1]

        class Sub(Base):
            @functools.cached_property
            def cached(self): pass

            @property
            def prop(self): pass

            @staticmethod
            def static(): pass

        held = vars(Sub)
        for _ in range(N):
            self.assertIs(getattr(Sub, "cached"), held["cached"])
            self.assertIs(getattr(Sub, "prop"), held["prop"])
            self.assertIs(getattr(Sub, "static"), held["static"].__func__)
            self.assertIs(getattr(Sub, "slot"), vars(Base)["slot"])
            self.assertIs(getattr(Sub, "method"), vars(Base)["method"])
            self.assertIs(getattr(Sub, "value"), Base.value)
            self.assertIs(getattr(Sub, "__weakref__"),
                          vars(Base)["__weakref__"])
            self.assertIs(getattr(Sub, "__class__"), type)
            self.assertTrue(hasattr(Sub, "cached"))
            self.assertFalse(hasattr(Sub, "missing"))
            self.assertEqual(getattr(Sub, "__name__"), "Sub")

    def test_a_descriptor_asked_of_the_class(self):
        class Descriptor:
            result = None

            def __get__(self, obj, owner=None):
                if self.result is None:
                    raise AttributeError("nothing yet")
                return self.result, obj, owner

        class C:
            d = Descriptor()

        def read(default):
            return getattr(C, "d", default), hasattr(C, "d")

        for _ in range(N):
            self.assertEqual(read(5), (5, False))
            with self.assertRaises(AttributeError) as caught:
                getattr(C, "d")
        self.assertEqual(str(caught.exception), "nothing yet")
        Descriptor.result = 7
        for _ in range(N):
            self.assertEqual(read(5), ((7, None, C), True))
            self.assertEqual(getattr(C, "d"), (7, None, C))
        del Descriptor.__get__
        for _ in range(N):
            self.assertIs(getattr(C, "d"), vars(C)["d"])
        C.d = 3
        for _ in range(N):
            self.assertEqual(read(5), (3, True))
        del C.d
        for _ in range(N):
            self.assertEqual(read(5), (5, False))

    def test_a_descriptor_that_raises_something_else(self):
        class Descriptor:
            def __get__(self, obj, owner):
                raise KeyError(owner.__name__)

        class C:
            d = Descriptor()

        for _ in range(N):
            with self.assertRaises(KeyError):
                getattr(C, "d", None)
            with self.assertRaises(KeyError):
                hasattr(C, "d")

    def test_abstract_flags(self):
        def plain(self): pass

        def marked(self): pass
        marked.__isabstractmethod__ = True

        def falsy(self): pass
        falsy.__isabstractmethod__ = []

        class Odd:
            __isabstractmethod__ = True

            def __call__(self): pass

        name = "__isabstractmethod__"
        cases = [
            (plain, False), (marked, True), (falsy, []),
            (property(plain), False), (property(marked), True),
            (property(plain, marked), True), (property(falsy), False),
            (property(plain, plain, plain), False),
            (property(Odd()), True), (property(len), False),
            (property(), False), (len, False), (object.__init__, False),
            (None, False), (3, False), ("x", False), ([], False),
            (classmethod(marked), True), (staticmethod(plain), False),
        ]
        for _ in range(N):
            for value, flag in cases:
                self.assertEqual(getattr(value, name, False), flag)
        for value, there in [(plain, False), (marked, True),
                             (property(plain), True), (len, False),
                             (3, False)]:
            for _ in range(N):
                self.assertEqual(hasattr(value, name), there)
        for _ in range(N):
            self.assertFalse(getattr(plain, name, False))
        plain.__isabstractmethod__ = 1
        for _ in range(N):
            self.assertEqual(getattr(plain, name, False), 1)
            self.assertIs(getattr(property(plain), name), True)
        del plain.__isabstractmethod__
        for _ in range(N):
            self.assertFalse(getattr(plain, name, False))
            with self.assertRaises(AttributeError):
                getattr(plain, name)


if __name__ == "__main__":
    unittest.main()
