"""Classes whose `__new__` only returns `object.__new__(cls)`.

While the names such a `__new__` reads still resolve as they did, a call
of the class can construct the instance as though `__new__` were
`object.__new__` and run `__init__` on it. Rebinding those names, the
`cls is X` swap, argument errors, replaced code and profilers must all keep
CPython's behavior.
"""

import abc
import sys
import unittest


SOURCE = '''
class Base:
    def __new__(cls, *args, **kwargs):
        if cls is Base:
            cls = Sub
        return object.__new__(cls)

    def __init__(self, *args):
        self.args = args
        self.kind = "base"


class Sub(Base):
    def __init__(self, *args):
        self.args = args
        self.kind = "sub"


class Other(Base):
    pass


class Fixed:
    def __new__(cls, x):
        return object.__new__(cls)

    def __init__(self, x):
        self.x = x


class Raises:
    def __new__(cls, *args, **kwargs):
        return object.__new__(cls)

    def __init__(self, v):
        if v < 0:
            raise ValueError(v)
        self.v = v


def make(cls, n, *args):
    out = None
    for _ in range(n):
        out = cls(*args)
    return out


def make_fixed(n):
    out = None
    for i in range(n):
        out = Fixed(i)
    return out
'''


def namespace():
    ns = {"__name__": "trivial_new_ns"}
    exec(SOURCE, ns)
    return ns


class TrivialNewTests(unittest.TestCase):
    def test_instances(self):
        ns = namespace()
        for _ in range(3):
            s = ns["make"](ns["Sub"], 3000, 1, 2)
            self.assertIs(type(s), ns["Sub"])
            self.assertEqual((s.args, s.kind), ((1, 2), "sub"))
            o = ns["make"](ns["Other"], 3000, "x")
            self.assertIs(type(o), ns["Other"])
            self.assertEqual((o.args, o.kind), (("x",), "base"))
            f = ns["make_fixed"](3000)
            self.assertIs(type(f), ns["Fixed"])
            self.assertEqual(f.x, 2999)

    def test_swap_still_runs(self):
        ns = namespace()
        b = ns["make"](ns["Base"], 3000, 5)
        self.assertIs(type(b), ns["Sub"])
        self.assertEqual((b.args, b.kind), ((5,), "sub"))

    def test_rebinding_object(self):
        ns = namespace()
        ns["make"](ns["Sub"], 3000)
        made = []

        class Fake:
            @staticmethod
            def __new__(cls):
                made.append(cls)
                return 42

        ns["object"] = Fake
        self.assertEqual(ns["Sub"](), 42)
        self.assertEqual(ns["make"](ns["Sub"], 10), 42)
        self.assertEqual(len(made), 11)
        del ns["object"]
        s = ns["make"](ns["Sub"], 3000, 1)
        self.assertIs(type(s), ns["Sub"])
        self.assertEqual(s.args, (1,))

    def test_rebinding_swap_name(self):
        ns = namespace()
        ns["make"](ns["Sub"], 3000)
        # `cls is Base` now holds for `Sub`: it becomes `Sub` again, so
        # the result is the same, but the swap's own name is read.
        ns["Base"] = ns["Sub"]
        s = ns["make"](ns["Sub"], 3000, 7)
        self.assertIs(type(s), ns["Sub"])
        self.assertEqual(s.args, (7,))
        # Now `Sub` swaps to `Other`, which isn't a subclass of `Sub`: the
        # instance comes back without `__init__` run on it.
        sub = ns["Sub"]
        ns["Sub"] = ns["Other"]
        o = ns["make"](sub, 10, 8)
        self.assertIs(type(o), ns["Other"])
        self.assertFalse(hasattr(o, "args"))

    def test_unbound_swap_name(self):
        ns = namespace()
        sub = ns["Sub"]
        ns["make"](sub, 3000)
        del ns["Base"]
        with self.assertRaises(NameError):
            ns["make"](sub, 1)

    def test_rebinding_other_globals(self):
        ns = namespace()
        exec(
            "def churn(n):\n"
            "    global counter\n"
            "    out = None\n"
            "    for i in range(n):\n"
            "        counter = i\n"
            "        out = Sub(i)\n"
            "    return out\n",
            ns,
        )
        s = ns["churn"](3000)
        self.assertEqual((s.args, ns["counter"]), ((2999,), 2999))
        ns["extra"] = 1
        s = ns["churn"](3000)
        self.assertEqual(s.args, (2999,))

    def test_argument_errors(self):
        ns = namespace()
        ns["make_fixed"](3000)
        with self.assertRaisesRegex(TypeError, "__new__"):
            ns["Fixed"]()
        with self.assertRaisesRegex(TypeError, "__new__"):
            ns["Fixed"](1, 2)
        self.assertEqual(ns["Fixed"](x=3).x, 3)

    def test_init_errors(self):
        ns = namespace()
        self.assertEqual(ns["make"](ns["Raises"], 3000, 1).v, 1)
        with self.assertRaises(ValueError):
            ns["make"](ns["Raises"], 1, -1)

    def test_replaced_code(self):
        ns = namespace()
        ns["make"](ns["Sub"], 3000)

        def other(cls, *args, **kwargs):
            return "replaced"

        ns["Base"].__new__.__code__ = other.__code__
        self.assertEqual(ns["make"](ns["Sub"], 10), "replaced")

    def test_profiler_sees_new(self):
        ns = namespace()
        ns["make"](ns["Sub"], 3000)
        names = []

        def prof(frame, event, arg):
            if event == "call":
                names.append(frame.f_code.co_name)

        sys.setprofile(prof)
        try:
            ns["make"](ns["Sub"], 2)
        finally:
            sys.setprofile(None)
        self.assertEqual(names.count("__new__"), 2)
        self.assertEqual(names.count("__init__"), 2)

    def test_abstract_class(self):
        class Abstract(abc.ABC):
            def __new__(cls, *args, **kwargs):
                return object.__new__(cls)

            def __init__(self):
                self.ok = True

            @abc.abstractmethod
            def method(self):
                pass

        for _ in range(100):
            with self.assertRaises(TypeError):
                Abstract()


    def test_object_new_in_a_running_new(self):
        # `object.__new__(cls)` inside a `__new__` that does more than
        # allocate, called from compiled code.
        class Counted:
            made = 0

            def __new__(cls, *args):
                Counted.made += 1
                return object.__new__(cls)

        class IntSub(int):
            pass

        def build(cls, n):
            out = None
            for _ in range(n):
                out = cls(1)
            return out

        c = build(Counted, 3000)
        self.assertIs(type(c), Counted)
        self.assertEqual(Counted.made, 3000)

        class Picky:
            def __new__(cls, target):
                return object.__new__(target)

        def pick(n, target):
            out = None
            for _ in range(n):
                out = Picky(target)
            return out

        self.assertIs(type(pick(3000, Counted)), Counted)
        with self.assertRaises(TypeError):
            pick(1, IntSub)
        with self.assertRaises(TypeError):
            pick(1, 5)
        with self.assertRaises(TypeError):
            pick(1, int)

    def test_conditional_swap(self):
        import types

        mod = types.ModuleType("platformish")
        mod.name = "posix"
        ns = {"__name__": "trivial_new_cond", "mod": mod}
        exec(
            "class Root:\n"
            "    def __new__(cls, *args, **kwargs):\n"
            "        if cls is Root:\n"
            "            cls = WinLeaf if mod.name == 'nt' else PosixLeaf\n"
            "        return object.__new__(cls)\n"
            "    def __init__(self, *args):\n"
            "        self.args = args\n"
            "class PosixLeaf(Root):\n"
            "    pass\n"
            "class WinLeaf(Root):\n"
            "    def __init__(self, *args):\n"
            "        self.args = ('win',) + args\n"
            "class Own(Root):\n"
            "    made = 0\n"
            "    def __new__(cls, *args):\n"
            "        Own.made += 1\n"
            "        return object.__new__(cls)\n"
            "class Stranger:\n"
            "    def __init__(self, *args):\n"
            "        self.args = 'stranger'\n"
            "def make(n, *args):\n"
            "    out = None\n"
            "    for _ in range(n):\n"
            "        out = Root(*args)\n"
            "    return out\n",
            ns,
        )
        r = ns["make"](3000, 1, 2)
        self.assertIs(type(r), ns["PosixLeaf"])
        self.assertEqual(r.args, (1, 2))
        # The pick's name rebound in place mid-loop, beside other stores.
        exec(
            "def churn(n):\n"
            "    global PosixLeaf, counter\n"
            "    kept = PosixLeaf\n"
            "    out = []\n"
            "    for i in range(n):\n"
            "        counter = i\n"
            "        if i == n - 1:\n"
            "            PosixLeaf = WinLeaf\n"
            "        out.append(type(Root()))\n"
            "    PosixLeaf = kept\n"
            "    return out\n",
            ns,
        )
        kinds = ns["churn"](3000)
        self.assertEqual(kinds[:-1], [ns["PosixLeaf"]] * 2999)
        self.assertIs(kinds[-1], ns["WinLeaf"])
        mod.name = "nt"
        r = ns["make"](10, 3)
        self.assertIs(type(r), ns["WinLeaf"])
        self.assertEqual(r.args, ("win", 3))
        mod.name = "posix"
        ns["make"](3000)
        # A pick whose own `__new__` differs: the root's runs, then the
        # pick's `__init__`, never the pick's `__new__`.
        ns["PosixLeaf"] = ns["Own"]
        r = ns["make"](10, 4)
        self.assertIs(type(r), ns["Own"])
        self.assertEqual((r.args, ns["Own"].made), ((4,), 0))
        # A pick that isn't a subclass: no `__init__`.
        ns["PosixLeaf"] = ns["Stranger"]
        r = ns["make"](10, 5)
        self.assertIs(type(r), ns["Stranger"])
        self.assertFalse(hasattr(r, "args"))
        del mod.name
        with self.assertRaises(AttributeError):
            ns["make"](1)

if __name__ == "__main__":
    unittest.main()
