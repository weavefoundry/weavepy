"""Type tests over a local (type(x) is C, type(x) in (A, B), isinstance(x, C))
and builtin constructors (bool(x), int(x), list(x)) in hot loops, truth
tests of instances of several classes, hasattr and getattr of dunder names
across receivers, and class name, module and MRO reads at sites that see
several classes."""

import abc
import enum
import unittest

HOT = 3000


class Base:
    pass


class Mid(Base):
    pass


class Leaf(Mid):
    pass


class Other:
    pass


class Shape(abc.ABC):
    @abc.abstractmethod
    def area(self):
        ...


class Square(Shape):
    def area(self):
        return 1


class Color(enum.Enum):
    RED = 1


class EqMeta(type):
    def __eq__(cls, other):
        return True

    def __ne__(cls, other):
        return False

    __hash__ = type.__hash__


class Agreeable(metaclass=EqMeta):
    pass


class CheckMeta(type):
    calls = 0

    def __instancecheck__(cls, obj):
        CheckMeta.calls += 1
        return isinstance(obj, int)


class Intish(metaclass=CheckMeta):
    pass


class Liar:
    @property
    def __class__(self):
        return Base


def _fn():
    pass


MIXED = [1, "a", 2.5, None, (1,), [1], {1: 2}, Base(), Mid(), Leaf(), _fn, len,
         3, "b", b"x", {1}, Color.RED, Square(), True, 1j, Other(), Agreeable(),
         Liar(), 10 ** 30, range(3), bytearray(b"x"), frozenset((1,)), Base, int]


class TypeIsTest(unittest.TestCase):
    def test_is_and_is_not(self):
        def count(vs):
            n = m = 0
            for _ in range(HOT // len(vs) + 1):
                for v in vs:
                    if type(v) is int:
                        n += 1
                    if type(v) is not str:
                        m += 1
            return n, m

        reps = HOT // len(MIXED) + 1
        ints = sum(type(v) is int for v in MIXED)
        not_strs = sum(type(v) is not str for v in MIXED)
        self.assertEqual(count(MIXED), (ints * reps, not_strs * reps))
        self.assertEqual(ints, 3)

    def test_is_against_a_local_class(self):
        def count(vs, cls):
            n = 0
            for _ in range(HOT // len(vs) + 1):
                for v in vs:
                    if type(v) is cls:
                        n += 1
            return n

        reps = HOT // len(MIXED) + 1
        self.assertEqual(count(MIXED, Mid), reps)
        self.assertEqual(count(MIXED, bool), reps)
        self.assertEqual(count(MIXED, type), 2 * reps)

    def test_equality_uses_the_metaclass(self):
        def count(vs):
            n = m = 0
            for _ in range(HOT // len(vs) + 1):
                for v in vs:
                    if type(v) == str:
                        n += 1
                    if type(v) != Base:
                        m += 1
            return n, m

        reps = HOT // len(MIXED) + 1
        # Agreeable's metaclass says it equals everything.
        eq = sum(1 for v in MIXED if type(v) is str or type(v) is Agreeable)
        ne = sum(1 for v in MIXED if type(v) is not Base and type(v) is not Agreeable)
        self.assertEqual(count(MIXED), (eq * reps, ne * reps))

    def test_value_of_the_class(self):
        def names(vs):
            out = []
            for _ in range(HOT // len(vs) + 1):
                out = [type(v) for v in vs]
                for v in vs:
                    t = type(v)
                    out.append(t)
            return out

        got = names(MIXED)
        self.assertEqual(got[:len(MIXED)], got[len(MIXED):])
        self.assertIs(got[7], Base)
        self.assertIs(got[22], Liar)
        self.assertIs(got[-1], type)

    def test_unbound_local_raises(self):
        def f(flag):
            if flag:
                v = 1
            return type(v) is int

        for _ in range(HOT):
            self.assertTrue(f(True))
        with self.assertRaises(UnboundLocalError):
            f(False)

        def g(flag):
            if flag:
                v = 1
            return isinstance(v, int)

        for _ in range(HOT):
            self.assertTrue(g(True))
        with self.assertRaises(UnboundLocalError):
            g(False)

    def test_rebinding_the_global(self):
        ns = {}
        exec(
            "def f(vs):\n"
            "    n = 0\n"
            "    for v in vs:\n"
            "        if type(v) is K:\n"
            "            n += 1\n"
            "        if isinstance(v, K):\n"
            "            n += 10\n"
            "    return n\n",
            ns,
        )
        f = ns["f"]
        vs = [1, "a", 2.5, True] * 5
        ns["K"] = int
        for _ in range(HOT // 20):
            self.assertEqual(f(vs), 5 + 100)
        ns["K"] = str
        self.assertEqual(f(vs), 5 + 50)
        ns["K"] = float
        self.assertEqual(f(vs), 5 + 50)
        ns["type"] = lambda v: float
        self.assertEqual(f(vs), 20 + 50)
        del ns["type"]
        ns["isinstance"] = lambda v, k: False
        self.assertEqual(f(vs), 5)
        del ns["isinstance"]
        ns["K"] = (int, str)
        self.assertEqual(f(vs), 150)
        del ns["K"]
        with self.assertRaises(NameError):
            f(vs)


class IsinstanceTest(unittest.TestCase):
    def test_one_class(self):
        def count(vs):
            a = b = c = d = 0
            for _ in range(HOT // len(vs) + 1):
                for v in vs:
                    if isinstance(v, int):
                        a += 1
                    if isinstance(v, Mid):
                        b += 1
                    if isinstance(v, Shape):
                        c += 1
                    if isinstance(v, type):
                        d += 1
            return a, b, c, d

        reps = HOT // len(MIXED) + 1
        self.assertEqual(count(MIXED), (4 * reps, 2 * reps, reps, 2 * reps))

    def test_class_property_answers(self):
        def count(vs):
            n = 0
            for _ in range(HOT // len(vs) + 1):
                for v in vs:
                    if isinstance(v, Base):
                        n += 1
            return n

        # Base(), Mid(), Leaf() and the instance whose __class__ says Base.
        self.assertEqual(count(MIXED), 4 * (HOT // len(MIXED) + 1))

    def test_tuple_of_classes(self):
        def count(vs):
            a = b = 0
            for _ in range(HOT // len(vs) + 1):
                for v in vs:
                    if isinstance(v, (int, str)):
                        a += 1
                    if isinstance(v, (Other, Leaf, bytes, float)):
                        b += 1
            return a, b

        reps = HOT // len(MIXED) + 1
        self.assertEqual(count(MIXED), (6 * reps, 4 * reps))

    def test_local_spec(self):
        def count(vs, spec):
            n = 0
            for _ in range(HOT // len(vs) + 1):
                for v in vs:
                    if isinstance(v, spec):
                        n += 1
            return n

        reps = HOT // len(MIXED) + 1
        self.assertEqual(count(MIXED, str), 2 * reps)
        self.assertEqual(count(MIXED, (Base, complex)), 5 * reps)
        self.assertEqual(count(MIXED, int | str), 6 * reps)
        with self.assertRaises(TypeError):
            count(MIXED, 3)

    def test_instancecheck_runs(self):
        def count(vs):
            n = 0
            for _ in range(HOT // len(vs) + 1):
                for v in vs:
                    if isinstance(v, Intish):
                        n += 1
            return n

        CheckMeta.calls = 0
        reps = HOT // len(MIXED) + 1
        self.assertEqual(count(MIXED), 4 * reps)
        self.assertEqual(CheckMeta.calls, len(MIXED) * reps)

    def test_order_in_a_tuple(self):
        def count(vs):
            n = 0
            for _ in range(HOT // len(vs) + 1):
                for v in vs:
                    if isinstance(v, (Intish, str)):
                        n += 1
            return n

        CheckMeta.calls = 0
        reps = HOT // len(MIXED) + 1
        self.assertEqual(count(MIXED), 6 * reps)
        self.assertEqual(CheckMeta.calls, len(MIXED) * reps)

    def test_register_after_warm(self):
        class Reg(abc.ABC):
            pass

        def count(vs):
            n = 0
            for v in vs:
                if isinstance(v, Reg):
                    n += 1
            return n

        vs = [Other(), Base(), 1] * 4
        for _ in range(HOT // 12):
            self.assertEqual(count(vs), 0)
        Reg.register(Other)
        self.assertEqual(count(vs), 4)
        Reg.register(int)
        self.assertEqual(count(vs), 8)

    def test_bases_change_after_warm(self):
        class P:
            pass

        class Q:
            pass

        class R(P):
            pass

        def count(vs):
            n = 0
            for v in vs:
                if isinstance(v, Q):
                    n += 1
            return n

        vs = [R(), P(), Q()] * 4
        for _ in range(HOT // 12):
            self.assertEqual(count(vs), 4)
        R.__bases__ = (Q,)
        self.assertEqual(count(vs), 8)

    def test_class_reassigned(self):
        def count(vs):
            n = 0
            for v in vs:
                if isinstance(v, Other):
                    n += 1
                if type(v) is Other:
                    n += 10
            return n

        class Swap:
            pass

        vs = [Swap(), Swap(), Other()]
        for _ in range(HOT // 3):
            self.assertEqual(count(vs), 11)
        vs[0].__class__ = Other
        self.assertEqual(count(vs), 22)


class Truthy:
    def __init__(self, v):
        self.v = v

    def __bool__(self):
        return self.v


class Sized:
    def __init__(self, n):
        self.n = n

    def __len__(self):
        return self.n


class BadBool:
    def __bool__(self):
        return 3


class Hashed:
    def __init__(self, h):
        self.h = h

    def __hash__(self):
        return self.h

    def __eq__(self, other):
        return self is other


class Unhashable:
    __hash__ = None


class Lazy:
    def __init__(self):
        self.seen = []

    def __getattr__(self, name):
        self.seen.append(name)
        if name.startswith("x"):
            return name
        raise AttributeError(name)


class Prop:
    calls = 0

    @property
    def p(self):
        Prop.calls += 1
        return 5

    @property
    def bad(self):
        Prop.calls += 1
        raise AttributeError("bad")

    @property
    def worse(self):
        raise ValueError("worse")


class FusedCallTest(unittest.TestCase):
    def test_membership(self):
        def count(vs):
            a = b = 0
            for _ in range(HOT // len(vs) + 1):
                for v in vs:
                    if type(v) in (int, float):
                        a += 1
                    if type(v) not in (str, Base, Mid, bytes):
                        b += 1
            return a, b

        reps = HOT // len(MIXED) + 1
        a = sum(1 for v in MIXED if type(v) is int or type(v) is float or type(v) is Agreeable)
        b = sum(1 for v in MIXED
                if type(v) is not Agreeable and not any(type(v) is t for t in (str, Base, Mid, bytes)))
        self.assertEqual(count(MIXED), (a * reps, b * reps))

    def test_membership_asks_the_metaclass_in_order(self):
        seen = []

        class Loud(type):
            def __eq__(cls, other):
                seen.append(other)
                return False

            __hash__ = type.__hash__

        class L(metaclass=Loud):
            pass

        def check(v):
            return type(v) in (L, int), type(v) in (int, L), type(v) in (str, L, float)

        for _ in range(HOT // 3):
            self.assertEqual(check(1), (True, True, False))
        del seen[:]
        self.assertEqual(check(1), (True, True, False))
        # int == L asks L's metaclass (reflected) where L comes before a match.
        self.assertEqual(seen, [int, int])
        del seen[:]
        self.assertEqual(check(L()), (True, True, True))
        self.assertEqual(seen, [int, str])

    def test_bool(self):
        def truths(vs):
            out = []
            for _ in range(HOT // len(vs) + 1):
                out = [bool(v) for v in vs]
            return out

        vs = MIXED + [0, "", 0.0, (), [], {}, set(), b"", Truthy(False), Truthy(True),
                      Sized(0), Sized(2), 0j, range(0), bytearray(), frozenset(), 10 ** 40,
                      Color.RED, Other(), _fn, len, abc]
        want = [True if v is abc else (len(v) > 0 if isinstance(v, (range, bytearray, frozenset))
                                       else (v.v if isinstance(v, Truthy)
                                             else (v.n > 0 if isinstance(v, Sized) else None)))
                for v in vs]
        got = truths(vs)
        for v, w, g in zip(vs, want, got):
            if w is not None:
                self.assertIs(g, w, v)
        self.assertEqual(got[:len(MIXED)], [True] * 3 + [False] + [True] * (len(MIXED) - 4))
        self.assertEqual(got[len(MIXED):len(MIXED) + 8], [False] * 8)

    def test_bool_refuses(self):
        def f(v):
            return bool(v)

        for _ in range(HOT):
            self.assertIs(f(1), True)
        with self.assertRaises(TypeError):
            f(BadBool())
        self.assertIs(f(""), False)
        with self.assertRaises(TypeError):
            f(NotImplemented)

    def test_other_constructors(self):
        def conv(vs):
            out = []
            for _ in range(HOT // len(vs) + 1):
                out = []
                for v in vs:
                    out.append((int(v), float(v), str(v)))
            return out

        self.assertEqual(conv([1, True, 2.5, "7"]),
                         [(1, 1.0, "1"), (1, 1.0, "True"), (2, 2.5, "2.5"), (7, 7.0, "7")])

        def seqs(vs):
            out = []
            for _ in range(HOT // len(vs) + 1):
                out = []
                for v in vs:
                    out.append((list(v), tuple(v)))
            return out

        got = seqs([[1, 2], (3,), "ab", {4: 5}, range(2)])
        self.assertEqual(got, [([1, 2], (1, 2)), ([3], (3,)), (["a", "b"], ("a", "b")),
                               ([4], (4,)), ([0, 1], (0, 1))])
        src = [1, 2]

        def copy(v):
            return list(v)

        for _ in range(HOT):
            c = copy(src)
        self.assertIsNot(c, src)
        with self.assertRaises(TypeError):
            copy(3)
        with self.assertRaises(ValueError):
            conv(["x"])

    def test_constructor_rebound(self):
        ns = {}
        exec("def f(v):\n    return bool(v), str(v), hasattr(v, 'real'), callable(v)\n", ns)
        f = ns["f"]
        for _ in range(HOT):
            self.assertEqual(f(0), (False, "0", True, False))
        ns["bool"] = lambda v: "b"
        ns["str"] = lambda v: "s"
        ns["hasattr"] = lambda v, n: "h"
        ns["callable"] = lambda v: "c"
        self.assertEqual(f(0), ("b", "s", "h", "c"))
        del ns["bool"], ns["str"], ns["hasattr"], ns["callable"]
        self.assertEqual(f(0), (False, "0", True, False))

    def test_hasattr_and_getattr(self):
        def probe(vs):
            out = []
            for _ in range(HOT // len(vs) + 1):
                out = []
                for v in vs:
                    out.append((hasattr(v, "area"), getattr(v, "v", None),
                                getattr(v, "missing", 7), hasattr(v, "__len__")))
            return out

        vs = [1, "a", Square(), Truthy(3), Base(), [1], None, Sized(1)]
        got = probe(vs)
        self.assertEqual([g[0] for g in got], [False, False, True, False, False, False, False, False])
        self.assertEqual([g[1] for g in got], [None, None, None, 3, None, None, None, None])
        self.assertEqual([g[2] for g in got], [7] * 8)
        self.assertEqual([g[3] for g in got], [False, True, False, False, False, True, False, True])

    def test_getattr_with_local_names(self):
        def read(v, names, default):
            out = []
            for name in names:
                out.append(getattr(v, name, default))
            return out

        t = Truthy(1)
        for _ in range(HOT // 3):
            got = read(t, ["v", "w", "__class__"], -1)
        self.assertEqual(got, [1, -1, Truthy])
        t.w = 2
        self.assertEqual(read(t, ["v", "w", "__class__"], -1), [1, 2, Truthy])
        with self.assertRaises(TypeError):
            read(t, [3], -1)

        def strict(v, name):
            return getattr(v, name)

        for _ in range(HOT):
            self.assertEqual(strict(t, "v"), 1)
        with self.assertRaises(AttributeError):
            strict(t, "nope")
        self.assertIs(strict(3, "__class__"), int)
        self.assertIs(strict(t, "__class__"), Truthy)
        self.assertIs(strict(Liar(), "__class__"), Base)
        self.assertIs(strict(Base, "__class__"), type)
        self.assertIs(strict(Square, "__class__"), abc.ABCMeta)

    def test_hooks_and_properties_run_once(self):
        def probe(v):
            return hasattr(v, "xa"), hasattr(v, "ya"), getattr(v, "xb", 0), getattr(v, "yb", 0)

        lazy = Lazy()
        for _ in range(HOT // 10):
            del lazy.seen[:]
            self.assertEqual(probe(lazy), (True, False, "xb", 0))
            self.assertEqual(lazy.seen, ["xa", "ya", "xb", "yb"])

        def props(v):
            return hasattr(v, "p"), hasattr(v, "bad"), getattr(v, "p", 0), getattr(v, "bad", 0)

        p = Prop()
        for i in range(HOT // 10):
            Prop.calls = 0
            self.assertEqual(props(p), (True, False, 5, 0))
            self.assertEqual(Prop.calls, 4)

        def worse(v):
            return hasattr(v, "worse")

        for _ in range(3):
            with self.assertRaises(ValueError):
                worse(p)

    def test_callable_hash_and_friends(self):
        def facts(vs):
            out = []
            for _ in range(HOT // len(vs) + 1):
                out = [(callable(v), id(v) == id(v)) for v in vs]
            return out

        vs = [1, _fn, len, Base, Base(), Truthy(1).__bool__, "a", None, Lazy]
        self.assertEqual([g[0] for g in facts(vs)],
                         [False, True, True, True, False, True, False, False, True])
        self.assertTrue(all(g[1] for g in facts(vs)))

        def hashes(vs):
            out = []
            for _ in range(HOT // len(vs) + 1):
                out = []
                for v in vs:
                    out.append(hash(v))
            return out

        h = Hashed(41)
        self.assertEqual(hashes([1, True, h, (1, 2), "a"])[:3], [1, 1, 41])
        self.assertEqual(hashes([(1, 2)]), [hash((1, 2))])
        with self.assertRaises(TypeError):
            hashes([1, [], 2])
        with self.assertRaises(TypeError):
            hashes([Unhashable()])

        def nums(a, b):
            return abs(a), min(a, b), max(a, b), divmod(a, b), round(a), pow(a, 2), max(a, 0)

        for _ in range(HOT):
            got = nums(-7, 2)
        self.assertEqual(got, (7, -7, 2, (-4, 1), -7, 49, 0))
        self.assertEqual(nums(-7.5, 2), (7.5, -7.5, 2, (-4.0, 0.5), -8, 56.25, 0))
        with self.assertRaises(TypeError):
            nums("a", 2)
        with self.assertRaises(ZeroDivisionError):
            nums(1, 0)

        def chars(c, n):
            return ord(c), chr(n), repr(c), hex(n), bin(n), format(n, "x")

        for _ in range(HOT):
            got = chars("a", 98)
        self.assertEqual(got, (97, "b", "'a'", "0x62", "0b1100010", "62"))
        with self.assertRaises(TypeError):
            chars("ab", 1)
        with self.assertRaises(ValueError):
            chars("a", -1)

    def test_unbound_arguments(self):
        def f(flag, v):
            if flag:
                name = "real"
                d = 0
            return getattr(v, name, d)

        for _ in range(HOT):
            self.assertEqual(f(True, 3), 3)
        with self.assertRaises(UnboundLocalError):
            f(False, 3)

    def test_issubclass(self):
        def count(cs):
            n = 0
            for _ in range(HOT // len(cs) + 1):
                for c in cs:
                    if issubclass(c, Base):
                        n += 1
                    if issubclass(c, (Shape, int)):
                        n += 10
            return n

        cs = [Base, Mid, Leaf, Other, int, bool, Square, str]
        self.assertEqual(count(cs), (3 + 30) * (HOT // len(cs) + 1))
        with self.assertRaises(TypeError):
            count([1])


class HasattrDunderTest(unittest.TestCase):
    def probe(self, v, name):
        r = False
        for _ in range(60):
            r = hasattr(v, name)
        return r

    def test_builtin_values(self):
        for v, name, want in [
            ([1], "__iter__", True), ((1,), "__iter__", True), ("a", "__iter__", True),
            ({1: 2}, "__len__", True), ({1}, "__contains__", True), (b"x", "__iter__", True),
            (1, "__iter__", False), (2.5, "__len__", False), (None, "__iter__", False),
            (True, "__index__", True), (1j, "__iter__", False), (1j, "__abs__", True),
            (range(3), "__iter__", True), (range(3), "__enter__", False),
            (bytearray(b"x"), "__iter__", True), (10 ** 30, "__index__", True),
            (10 ** 30, "__iter__", False), (frozenset(), "__hash__", True),
            ([1], "__hash__", True), ([1], "__fspath__", False),
        ]:
            with self.subTest(v=v, name=name):
                self.assertIs(self.probe(v, name), want)
                self.assertIs(self.probe(type(v)(), name) if type(v) not in (type(None), range) else want, want)

    def test_instance_gains_the_name(self):
        class E(ValueError):
            pass

        a, b = E("x"), E("y")
        self.assertFalse(self.probe(a, "__notes__"))
        self.assertFalse(self.probe(a, "__iter__"))
        self.assertFalse(self.probe(b, "__iter__"))
        b.add_note("n")
        self.assertTrue(self.probe(b, "__notes__"))
        self.assertFalse(self.probe(a, "__notes__"))
        a.__iter__ = lambda: iter(())
        self.assertTrue(self.probe(a, "__iter__"))
        self.assertFalse(self.probe(b, "__iter__"))
        del a.__iter__
        self.assertFalse(self.probe(a, "__iter__"))
        self.assertTrue(self.probe(a, "__traceback__"))
        self.assertTrue(self.probe(a, "__cause__"))
        self.assertTrue(self.probe(a, "__dict__"))
        self.assertFalse(self.probe(OSError(2, "m"), "__fspath__"))
        self.assertTrue(self.probe(OSError(2, "m"), "errno"))

    def test_class_gains_the_name(self):
        class E(KeyError):
            pass

        class Sub(E):
            pass

        e, s = E("k"), Sub("k")
        self.assertFalse(self.probe(e, "__len__"))
        self.assertFalse(self.probe(s, "__len__"))
        E.__len__ = lambda self: 0
        self.assertTrue(self.probe(e, "__len__"))
        self.assertTrue(self.probe(s, "__len__"))
        del E.__len__
        self.assertFalse(self.probe(e, "__len__"))
        self.assertFalse(self.probe(s, "__len__"))
        E.__getattr__ = lambda self, name: 1
        self.assertTrue(self.probe(e, "__len__"))
        self.assertTrue(self.probe(s, "__anything__"))
        del E.__getattr__
        self.assertFalse(self.probe(s, "__anything__"))

    def test_methods_defined_in_python(self):
        class It:
            def __iter__(self):
                return iter(())

            def __len__(self):
                return 0

            @property
            def __fancy__(self):
                raise AttributeError("no")

            __plain__ = 3

        class Sub(It):
            __slots__ = ()

        for v in (It(), Sub()):
            self.assertTrue(self.probe(v, "__iter__"))
            self.assertTrue(self.probe(v, "__len__"))
            self.assertFalse(self.probe(v, "__fancy__"))
            self.assertTrue(self.probe(v, "__plain__"))
            self.assertFalse(self.probe(v, "__enter__"))

        class Hook:
            def __getattribute__(self, name):
                if name == "__iter__":
                    raise AttributeError(name)
                return object.__getattribute__(self, name)

            def __iter__(self):
                return iter(())

        self.assertFalse(self.probe(Hook(), "__iter__"))

    def test_builtin_subclasses(self):
        class L(list):
            pass

        class D(dict):
            def __missing__(self, key):
                return 0

        x = L()
        self.assertTrue(self.probe(x, "__iter__"))
        self.assertFalse(self.probe(x, "__fspath__"))
        self.assertFalse(self.probe(L(), "__fspath__"))
        x.__fspath__ = lambda: "p"
        self.assertTrue(self.probe(x, "__fspath__"))
        self.assertFalse(self.probe(L(), "__fspath__"))
        self.assertTrue(self.probe(D(), "__missing__"))
        self.assertFalse(self.probe({}, "__missing__"))
        self.assertTrue(self.probe(D(), "__dict__"))

    def test_callables(self):
        class C:
            def m(self):
                pass

            def __call__(self):
                pass

        for v in (_fn, len, C().m, C, [].append, lambda: 0, C(), int, abc.ABC, Color):
            with self.subTest(v=v):
                self.assertTrue(self.probe(v, "__call__"))
        for v in (1, "a", None, Base(), Color.RED):
            with self.subTest(v=v):
                self.assertFalse(self.probe(v, "__call__"))

    def test_bound_methods(self):
        class C:
            def m(self):
                pass

            def n(self):
                pass

        c = C()
        self.assertFalse(self.probe(c.m, "__wrapped__"))
        self.assertFalse(self.probe(c.n, "__wrapped__"))
        self.assertFalse(self.probe(c.m, "tag"))
        C.m.tag = 1
        C.m.__wrapped__ = _fn
        self.assertTrue(self.probe(c.m, "tag"))
        self.assertTrue(self.probe(c.m, "__wrapped__"))
        self.assertFalse(self.probe(c.n, "tag"))
        self.assertFalse(self.probe(c.n, "__wrapped__"))
        self.assertTrue(self.probe(c.m, "__self__"))
        self.assertTrue(self.probe(c.m, "__func__"))
        self.assertTrue(self.probe(c.m, "__name__"))
        self.assertEqual(getattr(c.n, "__wrapped__", 5), 5)
        self.assertIs(getattr(c.m, "__wrapped__", 5), _fn)
        del C.m.tag
        self.assertFalse(self.probe(c.m, "tag"))

    def test_builtin_functions(self):
        for f in (len, [].append, str.lower, dict.fromkeys, abs, object.__init__, "a".join):
            with self.subTest(f=f):
                self.assertFalse(self.probe(f, "__wrapped__"))
                self.assertFalse(self.probe(f, "__code__"))
                self.assertFalse(self.probe(f, "__iter__"))
                self.assertFalse(self.probe(f, "__dict__"))
                self.assertTrue(self.probe(f, "__name__"))
                self.assertTrue(self.probe(f, "__qualname__"))
                self.assertTrue(self.probe(f, "__doc__"))
                self.assertTrue(self.probe(f, "__call__"))
                self.assertTrue(self.probe(f, "__repr__"))
                self.assertTrue(self.probe(f, "__reduce__"))
                self.assertEqual(getattr(f, "__wrapped__", 3), 3)
        self.assertTrue(self.probe(len, "__self__"))
        self.assertTrue(self.probe(len, "__module__"))
        self.assertFalse(self.probe(str.lower, "__module__"))
        self.assertTrue(self.probe(str.lower, "__objclass__"))
        self.assertFalse(self.probe(len, "__objclass__"))
        self.assertTrue(self.probe(str.lower, "__get__"))
        self.assertTrue(self.probe(len, "__text_signature__"))

    def test_builtin_exception_instances(self):
        a, b = ValueError("x"), ValueError("y")
        for name, want in [("__iter__", False), ("__len__", False), ("__fspath__", False),
                           ("__traceback__", True), ("__cause__", True), ("__context__", True),
                           ("__suppress_context__", True), ("__dict__", True),
                           ("__notes__", False), ("__reduce__", True), ("__str__", True)]:
            with self.subTest(name=name):
                self.assertIs(self.probe(a, name), want)
                self.assertIs(self.probe(b, name), want)
        b.add_note("n")
        self.assertTrue(self.probe(b, "__notes__"))
        self.assertFalse(self.probe(a, "__notes__"))
        a.__iter__ = 1
        self.assertTrue(self.probe(a, "__iter__"))
        self.assertFalse(self.probe(b, "__iter__"))
        self.assertFalse(self.probe(KeyError("k"), "__iter__"))
        self.assertFalse(self.probe(StopIteration(1), "__iter__"))
        self.assertTrue(self.probe(StopIteration(1), "value"))
        self.assertTrue(self.probe(ExceptionGroup("g", [ValueError()]), "exceptions"))
        self.assertFalse(self.probe(ExceptionGroup("g", [ValueError()]), "__iter__"))

    def test_getattr_defaults(self):
        class E(RuntimeError):
            pass

        e = E("x")
        for _ in range(60):
            self.assertEqual(getattr(e, "__iter__", 7), 7)
        e.__iter__ = 8
        self.assertEqual(getattr(e, "__iter__", 7), 8)
        self.assertEqual(getattr(E("y"), "__iter__", 7), 7)


class ClassNameReadsTest(unittest.TestCase):
    def test_several_classes_at_one_site(self):
        def read(vs):
            out = []
            for _ in range(HOT // len(vs) + 1):
                out = [(type(v).__name__, type(v).__qualname__, type(v).__module__, type(v).__mro__)
                       for v in vs]
            return out

        vs = [Base(), Mid(), Leaf(), Other(), 1, "a", Square(), Color.RED]
        got = read(vs)
        self.assertEqual([g[0] for g in got],
                         ["Base", "Mid", "Leaf", "Other", "int", "str", "Square", "Color"])
        self.assertEqual(got[2][1], "Leaf")
        self.assertEqual(got[0][2], __name__)
        self.assertEqual(got[4][2], "builtins")
        self.assertEqual(got[2][3], (Leaf, Mid, Base, object))
        self.assertIs(got[2][3], Leaf.__mro__)

    def test_metaclass_takes_the_name_over(self):
        class Meta(type):
            pass

        class A(metaclass=Meta):
            pass

        class B(A):
            pass

        def read(vs):
            return [(type(v).__qualname__, type(v).__module__, type(v).__mro__) for v in vs]

        vs = [A(), B(), 1, "a", 2.5]
        for _ in range(HOT // 5):
            got = read(vs)
        self.assertEqual(got[1][2], (B, A, object))
        self.assertTrue(got[0][0].endswith(".A"))
        def hook(cls, name):
            if name == "__qualname__":
                return "meta-" + type.__getattribute__(cls, "__name__")
            if name == "__module__":
                return "meta-module"
            if name == "__mro__":
                return ()
            return type.__getattribute__(cls, name)

        Meta.__getattribute__ = hook
        got = read(vs)
        self.assertEqual((got[0][0], got[1][0]), ("meta-A", "meta-B"))
        self.assertEqual((got[0][1], got[1][1]), ("meta-module", "meta-module"))
        self.assertEqual((got[0][2], got[1][2]), ((), ()))
        self.assertEqual(got[2], ("int", "builtins", (int, object)))
        del Meta.__getattribute__
        got = read(vs)
        self.assertTrue(got[1][0].endswith(".B"))
        self.assertEqual(got[1][1], __name__)
        self.assertEqual(got[1][2], (B, A, object))

        class Named(type):
            __module__ = property(lambda cls: "named-" + cls.__name__)

        class C(metaclass=Named):
            pass

        class Plain(type):
            pass

        class D(metaclass=Plain):
            pass

        vs = [C(), D(), C(), D()]
        for _ in range(HOT // 4):
            got = read(vs)
        self.assertEqual(got[0][1], "named-C")
        self.assertEqual(got[1][1], __name__)

    def test_names_read_off_locals(self):
        def read(classes):
            out = []
            for _ in range(HOT // len(classes) + 1):
                out = []
                for c in classes:
                    out.append((c.__qualname__, c.__module__, c.__mro__, c.__name__))
            return out

        got = read([Base, Mid, Leaf, int, Square, Color, dict, Other])
        self.assertEqual([g[3] for g in got],
                         ["Base", "Mid", "Leaf", "int", "Square", "Color", "dict", "Other"])
        self.assertEqual(got[5][2][0], Color)
        self.assertEqual(got[4][2], (Square, Shape, abc.ABC, object))
        self.assertEqual(got[3][:2], ("int", "builtins"))

    def test_names_reassigned(self):
        class A:
            pass

        class B(A):
            pass

        class C:
            pass

        def read(vs):
            return [(type(v).__qualname__, type(v).__module__, type(v).__mro__) for v in vs]

        vs = [A(), B(), C()]
        for _ in range(HOT // 3):
            got = read(vs)
        self.assertEqual(got[1][2], (B, A, object))
        A.__qualname__ = "Renamed"
        B.__module__ = "elsewhere"
        B.__bases__ = (C,)
        got = read(vs)
        self.assertEqual(got[0][0], "Renamed")
        self.assertEqual(got[1][1], "elsewhere")
        self.assertEqual(got[1][2], (B, C, object))
        self.assertEqual(got[2][0], C.__qualname__)
        C.__module__ = "third"
        self.assertEqual(read(vs)[2][1], "third")


if __name__ == "__main__":
    unittest.main()
