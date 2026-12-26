"""Attributes read off a module global: a class, an enum, or a module."""

import enum
import math
import re
import sys
import types
import unittest

N = 3000


class Color(enum.Enum):
    RED = 1
    GREEN = 2


class Level(enum.IntEnum):
    LOW = 1
    HIGH = 9


class Config:
    LIMIT = 10
    NAME = "abc"
    RATE = 0.5
    NONE = None
    ITEMS = [1, 2, 3]
    PATTERN = re.compile("a+")

    @staticmethod
    def twice(x):
        return x * 2

    @classmethod
    def label(cls):
        return cls.__name__

    def method(self):
        return self


class Meta(type):
    def __getattr__(cls, name):
        if name.startswith("dyn"):
            return len(name)
        raise AttributeError(name)

    @property
    def prop(cls):
        return cls.seed * 2


class WithMeta(metaclass=Meta):
    seed = 21


mod = types.ModuleType("mod")
mod.value = 5
mod.items = [1, 2]


def use_mod(n):
    total = 0
    for i in range(n):
        total += mod.value
    return total


class Reads(unittest.TestCase):
    def test_enum_members(self):
        def run(cs):
            red = other = 0
            for c in cs:
                if c is Color.RED:
                    red += 1
                elif c == Color.GREEN:
                    other += 1
                assert Color.RED.value == 1
            return red, other

        self.assertEqual(run([Color.RED, Color.GREEN] * N), (N, N))

        def level(n):
            return [Level.HIGH + i > Level.LOW for i in range(n)]

        self.assertEqual(level(N), [True] * N)

    def test_class_constants(self):
        def run(n):
            total = 0
            for i in range(n):
                total += Config.LIMIT + Config.RATE + len(Config.NAME)
                if Config.NONE is not None:
                    raise AssertionError
                total += Config.ITEMS[i % 3]
                assert Config.PATTERN.match("aa")
            return total

        self.assertEqual(run(N), 13.5 * N + 2 * N)

    def test_functions_off_a_class(self):
        def run(n):
            total = 0
            for i in range(n):
                f = Config.twice
                g = Config.label
                total += f(i) + len(g())
                assert Config.method is Config.__dict__["method"]
            return total

        self.assertEqual(run(N), sum(range(N)) * 2 + 6 * N)

    def test_modules(self):
        def run(n):
            total = 0.0
            for i in range(n):
                total += math.pi * i - math.e
            return total

        want = 0.0
        pi, e = math.pi, math.e
        for i in range(N):
            want += pi * i - e
        self.assertEqual(run(N), want)

    def test_metaclass_answers(self):
        def run(n):
            total = 0
            for i in range(n):
                total += WithMeta.seed + WithMeta.prop + WithMeta.dynabc
            return total

        self.assertEqual(run(N), (21 + 42 + 6) * N)
        with self.assertRaises(AttributeError):
            for i in range(N):
                WithMeta.nothing

    def test_in_small_functions(self):
        def is_red(c):
            return c is Color.RED

        def scaled(x):
            return x * Config.LIMIT + mod.value

        def run(n):
            total = 0
            for i in range(n):
                if is_red(Color.GREEN) or not is_red(Color.RED):
                    raise AssertionError
                total += scaled(i)
            return total

        mod.value = 5
        self.assertEqual(run(N), sum(range(N)) * 10 + 5 * N)

    def test_in_generator_expressions(self):
        def run(cs):
            return sum(1 for c in cs if c is Color.RED), any(
                c is Color.GREEN for c in cs
            )

        for _ in range(60):
            self.assertEqual(run([Color.RED] * 50), (50, False))


class Changes(unittest.TestCase):
    """A read follows whatever is stored between two of them."""

    def test_the_constant(self):
        class Local:
            pass

        def run(n):
            out = []
            for i in range(n):
                if i % 100 == 0:
                    Config.LIMIT = i
                    Config.NAME = "x" * (i // 100)
                out.append(Config.LIMIT + len(Config.NAME))
            return out

        try:
            self.assertEqual(run(N), [i // 100 * 101 for i in range(N)])
        finally:
            Config.LIMIT, Config.NAME = 10, "abc"

    def test_the_module(self):
        def run(n):
            out = []
            for i in range(n):
                if i % 100 == 0:
                    mod.value = i
                if i == n // 2:
                    mod.other = 1
                out.append(mod.value)
            return out

        try:
            self.assertEqual(run(N), [i // 100 * 100 for i in range(N)])
        finally:
            mod.value = 5

    def test_the_global(self):
        global Config
        saved = Config

        class Second:
            LIMIT = -1

        def run(n):
            global Config
            total = 0
            for i in range(n):
                if i == n // 2:
                    Config = Second
                total += Config.LIMIT
            return total

        try:
            self.assertEqual(run(N), N // 2 * 10 - N // 2)
        finally:
            Config = saved

    def test_deleting(self):
        def run(n):
            seen = 0
            for i in range(n):
                if i == n // 2:
                    del mod.value
                try:
                    seen += mod.value
                except AttributeError as e:
                    assert "value" in str(e)
                    return seen, i
            return seen, -1

        mod.value = 5
        self.assertEqual(run(N), (5 * (N // 2), N // 2))
        mod.value = 5
        self.assertEqual(use_mod(N), 5 * N)

    def test_the_metaclass(self):
        class M1(type):
            pass

        global Tagged

        class Tagged(metaclass=M1):
            tag = "own"

        def run(n):
            out = []
            for i in range(n):
                if i == n // 3:
                    M1.tag = property(lambda cls: "m1")
                if i == 2 * n // 3:
                    M1.tag = property(lambda cls: "m2")
                out.append(Tagged.tag)
            return out

        third = N // 3
        self.assertEqual(run(N), ["own"] * third + ["m1"] * third + ["m2"] * third)
        del Tagged

    def test_the_value_goes(self):
        gone = []

        class V:
            def __del__(self):
                gone.append(1)

        global Holder

        class Holder:
            v = V()

        def run(n):
            for i in range(n):
                Holder.v

        run(N)
        self.assertEqual(gone, [])
        Holder.v = None
        self.assertEqual(gone, [1])
        run(N)
        del Holder
        with self.assertRaises(NameError):
            run(1)

    def test_two_namespaces_share_a_code(self):
        def body(n):
            total = 0
            for i in range(n):
                total += thing.value
            return total

        class A:
            value = 1

        class B:
            value = 2

        f = types.FunctionType(body.__code__, {"thing": A, "range": range})
        g = types.FunctionType(body.__code__, {"thing": B, "range": range})
        for _ in range(20):
            self.assertEqual(f(N // 10), N // 10)
            self.assertEqual(g(N // 10), N // 10 * 2)

    def test_a_module_with_a_class_of_its_own(self):
        global odd
        odd = types.ModuleType("odd")
        odd.value = 1

        class Odd(types.ModuleType):
            def __getattr__(self, name):
                return name

        def run(n):
            out = 0
            for i in range(n):
                out += odd.value
            return out

        def other(n):
            return [odd.missing for i in range(n)]

        self.assertEqual(run(N), N)
        odd.__class__ = Odd
        self.assertEqual(run(N), N)
        self.assertEqual(other(N), ["missing"] * N)
        del odd

    def test_references(self):
        item = object()
        mod.obj = item

        def run(n):
            kept = []
            for i in range(n):
                kept.append(mod.obj)
            return kept

        before = sys.getrefcount(item)
        kept = run(N)
        self.assertEqual(sys.getrefcount(item), before + N)
        del kept
        self.assertEqual(sys.getrefcount(item), before)
        del mod.obj

    def test_a_replaced_module_value(self):
        # A store over a key the module already has, made while the reads
        # run compiled, frees the value before it.
        mod.items = []

        def swap(k):
            mod.items = [k, str(k)]

        def read():
            return mod.items

        def run(n):
            for k in range(n):
                swap(k)
                a = [k]
                self.assertEqual(read(), [k, str(k)])
                self.assertEqual(mod.items[0], k)
                del a

        run(3 * N)
        del mod.items

    def test_a_replaced_class_value(self):
        class Box:
            items = []

        scope = {"Box": Box}
        exec("def swap(k): Box.items = [k, str(k)]\n"
             "def read(): return Box.items\n", scope)
        for k in range(3 * N):
            scope["swap"](k)
            a = [k]
            self.assertEqual(scope["read"](), [k, str(k)])
            del a

    def test_a_replaced_global(self):
        scope = {"make": lambda k: type("Box", (), {"items": [k, str(k)]})}
        exec("def swap(k):\n    global Box\n    Box = make(k)\n"
             "def read(): return Box.items\n", scope)
        for k in range(N):
            scope["swap"](k)
            for _ in range(3):
                self.assertEqual(scope["read"](), [k, str(k)])

    def test_a_global_that_takes_turns(self):
        class A:
            items = "a"

        scope = {"A": A, "M": types.ModuleType("m"), "it": A}
        scope["M"].items = "m"
        exec("def turn(k):\n    global it\n    it = A if k & 1 else M\n"
             "def read(): return it.items\n", scope)
        for k in range(3 * N):
            scope["turn"](k)
            self.assertEqual(scope["read"](), "a" if k & 1 else "m")

    def test_a_function_compiled_in_pieces(self):
        # A body too large for one compile is compiled in pieces, and each
        # keeps the caches of its own reads.
        lines = ["def big(i):", "    out = []"]
        for k in range(120):
            lines.append(f"    a{k} = Names.f{k % 12} + i")
            lines.append(f"    out.append([a{k}, Names.word])")
            lines.append(f"    if a{k} < 0: out.append({{'k': a{k}}})")
        lines.append("    return out[-3:]")
        fields = {f"f{k}": k for k in range(12)}
        fields["word"] = "w"
        scope = {"Names": type("Names", (), fields)}
        exec("\n".join(lines), scope)
        big, names = scope["big"], scope["Names"]
        kept = []
        for i in range(4 * N):
            kept.append(big(i))
            if len(kept) > 200:
                del kept[:100]
            self.assertEqual(kept[-1], [[9 + i, "w"], [10 + i, "w"],
                                        [11 + i, "w"]])
        names.f11 = 100
        names.word = "v"
        self.assertEqual(big(1), [[10, "v"], [11, "v"], [101, "v"]])
        self.assertEqual(kept[-1][0], [9 + 4 * N - 1, "w"])


if __name__ == "__main__":
    unittest.main()
