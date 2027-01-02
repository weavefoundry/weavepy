"""`hasattr`, `getattr` with a default and caught misses on instances of
built-in subclasses: the payload's methods, names nothing has, instance
and class values that arrive and leave after a site is warm, hooks,
`__slots__`, enums and named tuples all answer as the full lookup does."""

import collections
import enum
import unittest


class L(list):
    pass


class S(str):
    pass


class D(dict):
    pass


class T(tuple):
    pass


class I(int):
    pass


class St(set):
    pass


class OD(collections.OrderedDict):
    pass


class DD(collections.defaultdict):
    pass


class Cn(collections.Counter):
    pass


class Dq(collections.deque):
    pass


def probe(obj, name):
    try:
        getattr(obj, name)
        caught = False
    except AttributeError as e:
        caught = (e.name, e.obj is obj)
    return hasattr(obj, name), getattr(obj, name, "DEF") != "DEF", caught


class PayloadNames(unittest.TestCase):
    HAS = {
        L: ["append", "count", "index", "__len__", "__dict__"],
        S: ["encode", "count", "index", "__len__", "__dict__"],
        D: ["keys", "__len__", "__dict__"],
        T: ["count", "index", "__len__", "__dict__"],
        I: ["bit_length", "real", "__dict__"],
        St: ["add", "__len__", "__dict__"],
        OD: ["keys", "move_to_end", "__len__", "__dict__"],
        DD: ["keys", "default_factory", "__len__", "__dict__"],
        Cn: ["keys", "most_common", "elements", "__len__", "__dict__"],
        Dq: ["append", "appendleft", "count", "index", "maxlen", "__len__", "__dict__"],
    }
    NAMES = [
        "encode", "append", "keys", "move_to_end", "default_factory", "most_common",
        "appendleft", "bit_length", "real", "nope", "_private", "__nope__", "__len__",
        "__dict__", "add", "x", "count", "index", "elements", "maxlen",
    ]

    def test_every_kind(self):
        for cls, has in self.HAS.items():
            obj = cls(list) if cls is DD else cls()
            for _ in range(3):
                for name in self.NAMES:
                    with self.subTest(cls=cls.__name__, name=name):
                        want = name in has
                        self.assertEqual(
                            probe(obj, name),
                            (want, want, False if want else (name, True)),
                        )

    def test_dict_miss_then_kinds_that_have_the_name(self):
        d, od, dd, cn = D(), OD(), DD(list), Cn()
        for _ in range(3):
            self.assertFalse(hasattr(d, "move_to_end"))
            self.assertTrue(hasattr(od, "move_to_end"))
            self.assertFalse(hasattr(d, "default_factory"))
            self.assertTrue(hasattr(dd, "default_factory"))
            self.assertFalse(hasattr(d, "most_common"))
            self.assertTrue(hasattr(cn, "most_common"))
            self.assertEqual(getattr(d, "elements", 0), 0)
            self.assertTrue(callable(getattr(cn, "elements", 0)))

    def test_messages(self):
        for obj, kind in [(L(), "L"), (S("s"), "S"), (D(), "D"), (T(), "T"), (I(1), "I"), (OD(), "OD"), (Dq(), "Dq")]:
            for _ in range(2):
                with self.assertRaises(AttributeError) as cm:
                    obj.nope
                self.assertEqual(str(cm.exception), f"'{kind}' object has no attribute 'nope'")
                self.assertEqual(cm.exception.name, "nope")
                self.assertIs(cm.exception.obj, obj)

    def test_context_is_kept(self):
        try:
            try:
                raise ValueError("ctx")
            except ValueError:
                L().nope
        except AttributeError as e:
            self.assertIsInstance(e.__context__, ValueError)
            self.assertEqual(e.name, "nope")


class TL(list):
    kind = None

    def meth(self):
        return 1

    @property
    def prop(self):
        return 2

    @property
    def bad(self):
        raise AttributeError("bad one")


class ValuesArriveAndLeave(unittest.TestCase):
    def test_class_and_instance_values(self):
        t = TL()
        for r in range(3):
            self.assertEqual(getattr(t, "kind", "DEF"), None if r == 0 else "own")
            self.assertTrue(hasattr(t, "meth"))
            self.assertEqual(getattr(t, "prop", "DEF"), 2)
            self.assertFalse(hasattr(t, "bad"))
            self.assertEqual(getattr(t, "bad", "DEF"), "DEF")
            self.assertEqual(hasattr(t, "late"), r == 2)
            self.assertEqual(getattr(t, "inst", "DEF"), "DEF" if r == 0 else 5)
            self.assertFalse(hasattr(t, "encode"))
            if r == 0:
                t.inst = 5
                t.kind = "own"
            if r == 1:
                TL.late = 7
        try:
            for _ in range(2):
                self.assertEqual((hasattr(t, "late"), hasattr(t, "inst")), (True, True))
                del TL.late, t.inst, t.kind
                self.assertEqual(
                    (hasattr(t, "late"), hasattr(t, "inst"), getattr(t, "kind", "DEF")),
                    (False, False, None),
                )
                TL.late = 9
                t.inst = 6
                t.kind = "again"
        finally:
            del TL.late

    def test_own_value_named_as_another_kinds_method(self):
        t = TL()
        for _ in range(3):
            self.assertFalse(hasattr(t, "encode"))
        t.encode = "mine"
        self.assertEqual((hasattr(t, "encode"), getattr(t, "encode", "DEF")), (True, "mine"))
        self.assertFalse(hasattr(TL(), "encode"))
        del t.encode
        self.assertEqual((hasattr(t, "encode"), getattr(t, "encode", "DEF")), (False, "DEF"))

    def test_base_class_gains_the_name(self):
        class Base(list):
            pass

        class Sub(Base):
            pass

        s = Sub()
        for _ in range(3):
            self.assertFalse(hasattr(s, "zap"))
        Base.zap = 1
        self.assertEqual((hasattr(s, "zap"), getattr(s, "zap", "DEF")), (True, 1))
        del Base.zap
        self.assertEqual((hasattr(s, "zap"), getattr(s, "zap", "DEF")), (False, "DEF"))

    def test_warm_sites(self):
        def caught(o, n=3000):
            k = 0
            for _ in range(n):
                try:
                    o.encode
                except AttributeError:
                    k += 1
            return k

        def probes(o, n=3000):
            k = 0
            for _ in range(n):
                if not hasattr(o, "encode"):
                    k += 1
                if getattr(o, "encode", None) is None:
                    k += 1
            return k

        class Own(list):
            pass

        lst = Own()
        self.assertEqual((caught(lst), probes(lst)), (3000, 6000))
        self.assertEqual((caught(S("x")), probes(S("x"))), (0, 0))
        lst.encode = 1
        self.assertEqual((caught(lst), probes(lst)), (0, 0))
        del lst.encode
        Own.encode = lambda self: 1
        self.assertEqual((caught(lst), probes(lst)), (0, 0))
        del Own.encode
        self.assertEqual((caught(lst), probes(lst)), (3000, 6000))


class Hooked(list):
    def __getattr__(self, name):
        if name == "magic":
            return 42
        raise AttributeError("Hooked has no " + name)


class Overridden(str):
    def __getattribute__(self, name):
        if name == "special":
            return "sp"
        return super().__getattribute__(name)


class Slotted(list):
    __slots__ = ("a",)


class AttrDict(dict):
    def __getattr__(self, k):
        try:
            return self[k]
        except KeyError:
            raise AttributeError(k)


class Fields(list):
    def __getattr__(self, k):
        if k == "first":
            return self[0]
        raise AttributeError(k)


class HooksAndSlots(unittest.TestCase):
    def test_hook(self):
        h = Hooked()
        for _ in range(3):
            self.assertTrue(hasattr(h, "magic"))
            self.assertFalse(hasattr(h, "nope"))
            self.assertEqual(getattr(h, "nope", "DEF"), "DEF")
            self.assertEqual(getattr(h, "magic", "DEF"), 42)
            self.assertTrue(hasattr(h, "append"))
            with self.assertRaises(AttributeError) as cm:
                h.nope
            self.assertEqual(str(cm.exception), "Hooked has no nope")
            self.assertEqual(cm.exception.name, "nope")
            self.assertIs(cm.exception.obj, h)

    def test_getattribute(self):
        g = Overridden("x")
        for _ in range(3):
            self.assertTrue(hasattr(g, "special"))
            self.assertFalse(hasattr(g, "nope"))
            self.assertTrue(hasattr(g, "upper"))
            self.assertEqual(getattr(g, "nope", "DEF"), "DEF")

    def test_slots(self):
        sl = Slotted()
        for _ in range(3):
            self.assertFalse(hasattr(sl, "a"))
            self.assertFalse(hasattr(sl, "b"))
            self.assertEqual(getattr(sl, "a", "DEF"), "DEF")
            self.assertTrue(hasattr(sl, "append"))
            with self.assertRaises(AttributeError):
                sl.a
            with self.assertRaises(AttributeError):
                sl.b
        sl.a = 1
        self.assertEqual((hasattr(sl, "a"), getattr(sl, "a", "DEF")), (True, 1))

    def test_attr_dict(self):
        a = AttrDict(x=1)
        f = Fields([7, 8])
        total = 0
        for _ in range(3000):
            total += a.x + f.first
        self.assertEqual(total, 24000)
        for _ in range(3):
            self.assertEqual(getattr(a, "nope", None), None)
            self.assertFalse(hasattr(f, "nope"))
            self.assertTrue(callable(a.keys))
            self.assertTrue(callable(f.append))
        a["late"] = 5
        self.assertEqual(a.late, 5)
        del a["x"]
        with self.assertRaises(AttributeError) as cm:
            a.x
        self.assertEqual((cm.exception.args, cm.exception.name), (("x",), "x"))
        a.x = "own"
        self.assertEqual(a.x, "own")
        self.assertNotIn("x", a)

    def test_leaf_subscript_of_the_payload(self):
        class Row(tuple):
            def first(self):
                return self[0]

            def tail(self):
                return self[1:]

        class Table(dict):
            def get_x(self):
                return self["x"]

        class Odd(list):
            def __getitem__(self, i):
                return "odd"

            def first(self):
                return self[0]

        r, t, o = Row((1, 2, 3)), Table(x=9), Odd([1])
        for _ in range(3000):
            self.assertEqual(r.first(), 1)
            self.assertEqual(r.tail(), (2, 3))
            self.assertEqual(t.get_x(), 9)
            self.assertEqual(o.first(), "odd")
        del t["x"]
        with self.assertRaises(KeyError):
            t.get_x()
        with self.assertRaises(IndexError):
            Row().first()


class Color(enum.IntEnum):
    RED = 1


class Name(enum.StrEnum):
    A = "a"


class EnumsAndNamedTuples(unittest.TestCase):
    def test_enums(self):
        for _ in range(3):
            self.assertTrue(hasattr(Color.RED, "value"))
            self.assertTrue(hasattr(Color.RED, "bit_length"))
            self.assertFalse(hasattr(Color.RED, "nope"))
            self.assertEqual(getattr(Color.RED, "nope", "DEF"), "DEF")
            self.assertTrue(hasattr(Name.A, "upper"))
            self.assertFalse(hasattr(Name.A, "nope"))
            self.assertTrue(hasattr(Name.A, "name"))

    def test_named_tuple(self):
        p = collections.namedtuple("P", "x y")(1, 2)
        for _ in range(3):
            self.assertTrue(hasattr(p, "x"))
            self.assertFalse(hasattr(p, "z"))
            self.assertEqual(getattr(p, "z", "DEF"), "DEF")
            self.assertTrue(hasattr(p, "count"))
            self.assertTrue(hasattr(p, "_asdict"))
            self.assertEqual(getattr(p, "_nope", "DEF"), "DEF")


if __name__ == "__main__":
    unittest.main()
