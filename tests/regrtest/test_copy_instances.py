"""`copy.copy` and `copy.deepcopy` of instances.

A plain class's instance is copied natively, alone or anywhere in a tree of
built-in containers: a new object of the class with the attributes of the
old one (their copies, for a deep copy), in order, without `__init__`. A
class with a hook that `copy` or `object.__reduce_ex__` asks for, one a
program registered, and an attribute named like a hook are Python's to copy,
which calls the hook.
"""

import abc
import copy
import copyreg
import enum
import gc
import sys
import unittest
import weakref
from dataclasses import dataclass, field


class Node:
    made = 0

    def __init__(self, value, children=()):
        Node.made += 1
        self.value = value
        self.children = list(children)


class Empty:
    pass


@dataclass
class Item:
    name: str
    price: float
    tags: list = field(default_factory=list)


@dataclass(frozen=True)
class Point:
    x: int
    y: list


@dataclass(slots=True)
class Slotted:
    a: int
    b: list


class Color(enum.Enum):
    RED = 1
    BLUE = [2]


class Flag(enum.IntFlag):
    A = 1
    B = 2


ROUNDS = 40


class CopyInstanceTests(unittest.TestCase):
    def test_deep(self):
        src = Node(1, [Node(2, [Node((3, [4]))]), Item("i", 1.5, ["t"]), Point(1, [2])])
        made = Node.made
        for _ in range(ROUNDS):
            out = copy.deepcopy(src)
            self.assertIs(type(out), Node)
            self.assertIsNot(out, src)
            self.assertEqual(list(vars(out)), ["value", "children"])
            self.assertIsNot(out.children, src.children)
            a, b, c = out.children
            self.assertIsNot(a, src.children[0])
            self.assertEqual(a.children[0].value, (3, [4]))
            self.assertIsNot(a.children[0].value[1], src.children[0].children[0].value[1])
            self.assertEqual(b, src.children[1])
            self.assertIsNot(b.tags, src.children[1].tags)
            self.assertEqual(c, Point(1, [2]))
            self.assertIsNot(c.y, src.children[2].y)
            self.assertEqual(vars(copy.deepcopy(Empty())), {})
        self.assertEqual(Node.made, made)

    def test_shallow(self):
        src = Node(1, [2])
        src.extra = [3]
        made = Node.made
        for _ in range(ROUNDS):
            out = copy.copy(src)
            self.assertIsNot(out, src)
            self.assertIs(type(out), Node)
            self.assertEqual(list(vars(out)), ["value", "children", "extra"])
            self.assertIs(out.children, src.children)
            self.assertIs(out.extra, src.extra)
            out.value = 5
            out.more = 1
            self.assertEqual(src.value, 1)
            self.assertFalse(hasattr(src, "more"))
        self.assertEqual(Node.made, made)

    def test_attribute_orders(self):
        for names in ("ab", "ba", "cab", "abcdefghijklmnopqrstuvwxyz"):
            src = Empty()
            for i, name in enumerate(names):
                setattr(src, name, [i])
            for f in (copy.copy, copy.deepcopy):
                out = f(src)
                self.assertEqual(list(vars(out)), list(names))
                self.assertEqual(vars(out), vars(src))
            del src.a
            self.assertEqual(vars(copy.deepcopy(src)), vars(src))
            self.assertEqual(vars(copy.copy(src)), vars(src))
        vars(src)[1] = "int key"
        self.assertEqual(vars(copy.deepcopy(src)), vars(src))
        self.assertEqual(vars(copy.copy(src)), vars(src))

    def test_sharing_and_cycles(self):
        shared = Item("s", 0, [])
        a = Node(shared, [shared, shared.tags])
        a.me = a
        a.dict = {"n": a, "s": shared}
        out = copy.deepcopy(a)
        self.assertIs(out.me, out)
        self.assertIs(out.dict["n"], out)
        self.assertIs(out.value, out.children[0])
        self.assertIs(out.value, out.dict["s"])
        self.assertIs(out.value.tags, out.children[1])
        self.assertIsNot(out.value, shared)
        ref = weakref.ref(out)
        del out
        gc.collect()
        self.assertIsNone(ref())
        x, y = copy.deepcopy((a, a))
        self.assertIs(x, y)

    def test_shared_dict(self):
        state = {"v": [1]}
        a, b = Empty(), Empty()
        a.__dict__ = state
        b.__dict__ = state
        x, y, s = copy.deepcopy([a, b, state])
        self.assertIs(x.v, y.v)
        self.assertIs(x.v, s["v"])
        self.assertIsNot(x.v, state["v"])
        x.w = 1
        self.assertFalse(hasattr(y, "w"))
        held = vars(a)
        out = copy.copy(a)
        self.assertIsNot(vars(out), held)
        self.assertEqual(vars(out), held)

    def test_containers(self):
        src = {
            "set": {1, "a", (2, 3)},
            "frozen": frozenset({1, 2}),
            "enum": {Color.RED: [Color.BLUE], Flag.A | Flag.B: 1},
            "types": [int, Node, len, self.id, None, 1j, Ellipsis],
            "obj": Node({"k": {7}}),
        }
        src["types"][3] = lambda: 0
        for _ in range(ROUNDS):
            out = copy.deepcopy(src)
            self.assertEqual(out["set"], src["set"])
            self.assertIsNot(out["set"], src["set"])
            self.assertEqual(out["frozen"], src["frozen"])
            self.assertEqual(out["enum"], src["enum"])
            self.assertIsNot(out["enum"][Color.RED], src["enum"][Color.RED])
            self.assertIs(out["enum"][Color.RED][0], Color.BLUE)
            for a, b in zip(out["types"], src["types"]):
                self.assertIs(a, b) if not isinstance(b, complex) else None
            self.assertEqual(out["obj"].value, {"k": {7}})
            out["obj"].value["k"].add(8)
        self.assertEqual(src["obj"].value, {"k": {7}})
        self.assertIs(copy.deepcopy(Color.RED), Color.RED)
        self.assertIs(copy.copy(Color.BLUE), Color.BLUE)

    def test_objects_as_keys(self):
        class Key:
            def __init__(self, n):
                self.n = n

            def __hash__(self):
                return hash(self.n)

            def __eq__(self, other):
                return isinstance(other, Key) and self.n == other.n

        k = Key(4)
        out = copy.deepcopy({k: [k], "s": {k}, "f": frozenset([k]), "t": {(1, k)}})
        (new,) = [x for x in out if isinstance(x, Key)]
        self.assertIsNot(new, k)
        self.assertEqual(new, k)
        self.assertIs(out[k][0], new)
        self.assertIs(next(iter(out["s"])), new)
        self.assertIn(k, out["f"])
        self.assertIs(next(iter(out["t"]))[1], new)

    def test_hooks(self):
        log = []

        def hook(name, result):
            def f(self, *args):
                log.append(name)
                return result(self, *args)

            return f

        def reduced(self, *args):
            return (Empty, (), {"r": 1})

        for name, result, shallow, deep in (
            ("__copy__", lambda self: "copied", "copied", None),
            ("__deepcopy__", lambda self, memo: "deep", None, "deep"),
            ("__reduce_ex__", reduced, Empty, Empty),
            ("__reduce__", reduced, Empty, Empty),
            ("__getstate__", lambda self: {"g": 1}, "g", "g"),
            ("__setstate__", lambda self, state: vars(self).update(s=state), "s", "s"),
            ("__getnewargs__", lambda self: (), "v", "v"),
            ("__getnewargs_ex__", lambda self: ((), {}), "v", "v"),
        ):
            for base in (False, True):
                cls = type("C", (Empty,), {name: hook(name, result)})
                if base:
                    cls = type("D", (cls,), {})
                x = cls()
                x.v = [1]
                for f, want in ((copy.copy, shallow), (copy.deepcopy, deep)):
                    for wrap in (False, True):
                        log.clear()
                        if wrap and f is copy.deepcopy:
                            out = f([[1], x])[1]
                        else:
                            out = f(x)
                        if want is None:
                            self.assertEqual(log, [])
                            self.assertEqual(out.v, [1])
                        else:
                            self.assertEqual(log, [name])
                            if isinstance(want, type):
                                self.assertIs(type(out), want)
                                self.assertEqual(out.r, 1)
                            elif want in ("copied", "deep"):
                                self.assertEqual(out, want)
                            else:
                                self.assertTrue(hasattr(out, want))

    def test_hook_added_later(self):
        class C:
            def __init__(self):
                self.v = [1]

        x = C()
        for _ in range(ROUNDS):
            self.assertEqual(copy.deepcopy(x).v, [1])
            self.assertEqual(copy.copy(x).v, [1])
        C.__deepcopy__ = lambda self, memo: "deep"
        C.__copy__ = lambda self: "shallow"
        self.assertEqual(copy.deepcopy([x]), ["deep"])
        self.assertEqual(copy.copy(x), "shallow")
        del C.__deepcopy__, C.__copy__
        self.assertIsNot(copy.deepcopy(x).v, x.v)
        self.assertIs(copy.copy(x).v, x.v)

    def test_hook_on_the_instance(self):
        x = Empty()
        x.__deepcopy__ = lambda memo: "mine"
        self.assertEqual(copy.deepcopy(x), "mine")
        y = Empty()
        y.__reduce_ex__ = lambda protocol: (Empty, (), {"p": protocol})
        self.assertEqual(copy.copy(y).p, 4)
        self.assertEqual(copy.deepcopy([y])[0].p, 4)

    def test_attribute_access_hooks(self):
        asked = []

        class G:
            def __getattr__(self, name):
                asked.append(name)
                raise AttributeError(name)

        x = G()
        x.v = [1]
        self.assertEqual(copy.deepcopy(x).v, [1])
        self.assertIn("__deepcopy__", asked)
        self.assertIn("__setstate__", asked)
        asked.clear()
        self.assertIs(copy.copy(x).v, x.v)
        self.assertIn("__setstate__", asked)

        class S:
            def __setattr__(self, name, value):
                raise AssertionError("the state goes in the __dict__")

        s = S()
        vars(s)["v"] = [1]
        self.assertEqual(copy.deepcopy(s).v, [1])
        self.assertIs(copy.copy(s).v, s.v)

    def test_registered(self):
        class R:
            pass

        def reduce(x):
            return (Empty, (), {"registered": True})

        x = R()
        x.v = 1
        self.assertEqual(copy.copy(x).v, 1)
        copyreg.pickle(R, reduce)
        try:
            self.assertTrue(copy.copy(x).registered)
            self.assertTrue(copy.deepcopy([x])[0].registered)
        finally:
            del copyreg.dispatch_table[R]
        self.assertEqual(copy.copy(x).v, 1)
        copy._deepcopy_dispatch[R] = lambda x, memo: "table"
        try:
            self.assertEqual(copy.deepcopy([x]), ["table"])
        finally:
            del copy._deepcopy_dispatch[R]
        self.assertEqual(copy.deepcopy([x])[0].v, 1)

    def test_constructors(self):
        news = []

        class N:
            def __new__(cls):
                news.append(cls)
                return super().__new__(cls)

        x = N()
        copy.copy(x)
        copy.deepcopy(x)
        self.assertEqual(news, [N, N, N])

        class Abstract(abc.ABC):
            @abc.abstractmethod
            def f(self): ...

        class Concrete(Abstract):
            def f(self): return self.v

        c = Concrete()
        c.v = [1]
        self.assertEqual(copy.deepcopy(c).f(), [1])
        self.assertIs(copy.copy(c).f(), c.v)

        class Meta(type):
            def __copy__(cls):
                return "from the metaclass"

        class M(metaclass=Meta):
            pass

        with self.assertRaises(TypeError):
            copy.copy(M())
        self.assertIs(type(copy.deepcopy(M())), M)

    def test_finalizers(self):
        gone = []

        class F:
            def __del__(self):
                gone.append(getattr(self, "tag", "?"))

        x = F()
        x.tag = "a"
        y = copy.deepcopy(x)
        y.tag = "b"
        del y
        gc.collect()
        self.assertEqual(gone, ["b"])
        z = copy.copy(x)
        z.tag = "c"
        del z
        gc.collect()
        self.assertEqual(gone, ["b", "c"])
        x.bad = sys
        with self.assertRaises(TypeError):
            copy.deepcopy([Node(1), x])

    def test_uncopyable(self):
        with self.assertRaises(TypeError):
            copy.deepcopy([Node(1), {"m": sys}])
        x = Node(1)
        x.gen = (i for i in ())
        with self.assertRaises(TypeError):
            copy.deepcopy(x)
        self.assertIs(copy.copy(x).gen, x.gen)

    def test_subclasses_of_builtins_and_slots(self):
        class L(list):
            pass

        class D(dict):
            pass

        class T(tuple):
            pass

        class S(set):
            pass

        values = [L([1]), D(a=[1]), T([[1]]), S([1]), Slotted(1, [2])]
        for x in values[:-1]:
            x.attr = [5]
        for _ in range(ROUNDS):
            out = copy.deepcopy(values)
            self.assertEqual(out, values)
            for a, b in zip(out, values):
                self.assertIs(type(a), type(b))
                self.assertIsNot(a, b)
            self.assertIsNot(out[0].attr, values[0].attr)
            self.assertIsNot(out[-1].b, values[-1].b)
        out = copy.copy(values[-1])
        self.assertEqual(out, values[-1])
        self.assertIs(out.b, values[-1].b)

    def test_mixed_tree(self):
        class Own:
            def __init__(self, inner):
                self.inner = inner

            def __deepcopy__(self, memo):
                return Own(copy.deepcopy(self.inner, memo))

        shared = Node([1])
        out = copy.deepcopy([shared, Own(shared), Own([shared])])
        self.assertIs(out[1].inner, out[0])
        self.assertIs(out[2].inner[0], out[0])
        self.assertIsNot(out[0], shared)

    def test_deep_tree(self):
        x = None
        for i in range(120):
            x = Node(i, [x])
        out = copy.deepcopy(x)
        n = 0
        while out is not None:
            n += 1
            (out,) = out.children
        self.assertEqual(n, 120)

    def test_memo(self):
        x = Node([1])
        memo = {}
        out = copy.deepcopy(x, memo)
        self.assertIs(memo[id(x)], out)
        self.assertIs(copy.deepcopy(x, memo), out)

    def test_tracing(self):
        seen = set()

        def tracer(frame, event, arg):
            seen.add(frame.f_code.co_name)

        x = Node(1)
        sys.settrace(tracer)
        try:
            copy.deepcopy(x)
            copy.copy(x)
        finally:
            sys.settrace(None)
        self.assertLessEqual({"copy", "deepcopy", "_reconstruct"}, seen)


if __name__ == "__main__":
    unittest.main()
