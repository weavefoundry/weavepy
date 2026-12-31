"""Modules whose __class__ was set to a class of one's own."""

import importlib
import importlib.util
import os
import sys
import tempfile
import types
import unittest


def imported(name, text):
    """A module that an import statement made, from a file."""
    with tempfile.TemporaryDirectory() as d:
        with open(os.path.join(d, name + ".py"), "w") as f:
            f.write(text)
        sys.path.insert(0, d)
        importlib.invalidate_caches()
        try:
            exec(f"import {name}")
        finally:
            sys.path.remove(d)
    return sys.modules[name]


def by_spec(name, text):
    with tempfile.TemporaryDirectory() as d:
        path = os.path.join(d, name + ".py")
        with open(path, "w") as f:
            f.write(text)
        spec = importlib.util.spec_from_file_location(name, path)
        m = importlib.util.module_from_spec(spec)
        sys.modules[name] = m
        spec.loader.exec_module(m)
    return m


def by_hand(name, text):
    m = types.ModuleType(name)
    sys.modules[name] = m
    exec(text, m.__dict__)
    return m


KINDS = (imported, by_spec, by_hand)
TEXT = "value = 3\nother = [1]\ndef double(x): return 2 * x\n"


def read(m, n):
    t = 0
    for _ in range(n):
        t += m.value
    return t


def call(m, n):
    t = 0
    for _ in range(n):
        t += m.double(2)
    return t


class Modules(unittest.TestCase):
    def setUp(self):
        self.addCleanup(sys.modules.pop, "classed_one", None)

    def each(self):
        for kind in KINDS:
            sys.modules.pop("classed_one", None)
            yield kind("classed_one", TEXT)

    def test_getattribute(self):
        for m in self.each():
            self.assertEqual((read(m, 400), call(m, 400)), (1200, 1600))
            seen = []

            class Watched(types.ModuleType):
                def __getattribute__(self, name):
                    seen.append(name)
                    return super().__getattribute__(name)

            m.__class__ = Watched
            self.assertEqual((read(m, 400), call(m, 400)), (1200, 1600))
            self.assertEqual(seen, ["value"] * 400 + ["double"] * 400)
            seen.clear()
            self.assertEqual(getattr(m, "value"), 3)
            self.assertTrue(hasattr(m, "other"))
            self.assertFalse(hasattr(m, "nothing"))
            self.assertEqual(getattr(m, "nothing", 5), 5)
            from classed_one import value
            self.assertEqual(value, 3)
            self.assertEqual(
                [n for n in seen if not n.startswith("__")],
                ["value", "other", "nothing", "nothing", "value"],
            )
            self.assertIs(type(m), Watched)
            object.__setattr__(m, "__class__", types.ModuleType)
            seen.clear()
            self.assertEqual((read(m, 400), call(m, 400)), (1200, 1600))
            self.assertEqual(seen, [])
            self.assertIs(type(m), types.ModuleType)

    def test_answers_of_its_own(self):
        for m in self.each():
            class Own(types.ModuleType):
                def __getattribute__(self, name):
                    if name == "value":
                        return 10
                    if name == "gone":
                        raise AttributeError("no such luck")
                    return types.ModuleType.__getattribute__(self, name)

                def __getattr__(self, name):
                    return "made " + name

            self.assertEqual(read(m, 300), 900)
            m.__class__ = Own
            self.assertEqual(read(m, 300), 3000)
            self.assertEqual(m.gone, "made gone")
            self.assertEqual(m.absent, "made absent")
            self.assertEqual(m.double(4), 8)
            self.assertEqual(vars(m)["value"], 3)
            with self.assertRaises(AttributeError):
                object.__getattribute__(m, "absent")

    def test_properties(self):
        for m in self.each():
            log = []

            class Config(types.ModuleType):
                @property
                def value(self):
                    return 7

                @value.setter
                def value(self, v):
                    log.append(("set", v))

                @value.deleter
                def value(self):
                    log.append("deleted")

                @property
                def fixed(self):
                    return self.other

                limit = 12
                double = None

                def triple(self, x):
                    return 3 * x

            self.assertEqual(read(m, 300), 900)
            m.__class__ = Config
            # (`m.value` where CPython specialized the site for modules
            # reads the namespace: not tested.)
            self.assertEqual([getattr(m, "value") for _ in range(300)], [7] * 300)
            m.value = 8
            del m.value
            self.assertEqual(log, [("set", 8), "deleted"])
            self.assertEqual(m.__dict__["value"], 3)
            self.assertEqual(m.fixed, [1])
            with self.assertRaises(AttributeError):
                m.fixed = 1
            self.assertEqual((m.limit, m.triple(2)), (12, 6))
            self.assertEqual(m.double(3), 6)
            m.limit = 13
            self.assertEqual((m.limit, Config.limit), (13, 12))

    def test_stores(self):
        for m in self.each():
            log = []

            class Stores(types.ModuleType):
                def __setattr__(self, name, value):
                    log.append((name, value))
                    super().__setattr__(name, value)

                def __delattr__(self, name):
                    log.append(name)
                    super().__delattr__(name)

            def fill(m, n):
                for i in range(n):
                    m.value = i

            fill(m, 300)
            m.__class__ = Stores
            fill(m, 300)
            self.assertEqual(log, [("value", i) for i in range(300)])
            self.assertEqual(m.value, 299)
            del m.value
            self.assertEqual(log[-1], "value")
            self.assertFalse(hasattr(m, "value"))
            with self.assertRaises(AttributeError):
                del m.value

    def lazy(self, use):
        with tempfile.TemporaryDirectory() as d:
            path = os.path.join(d, "classed_one.py")
            with open(path, "w") as f:
                f.write(TEXT + "loaded = __name__\n")
            loader = importlib.util.LazyLoader(
                importlib.machinery.SourceFileLoader("classed_one", path)
            )
            spec = importlib.util.spec_from_file_location(
                "classed_one", path, loader=loader
            )
            m = importlib.util.module_from_spec(spec)
            sys.modules["classed_one"] = m
            loader.exec_module(m)
            self.assertIsNot(type(m), types.ModuleType)
            self.assertNotIn("value", object.__getattribute__(m, "__dict__"))
            use(m)
            self.assertIs(type(m), types.ModuleType)
            self.assertEqual((m.loaded, call(m, 3)), ("classed_one", 12))

    def test_lazy_loader(self):
        self.lazy(lambda m: self.assertEqual(read(m, 300), 900))

    def test_lazy_loader_from(self):
        space = {}
        self.lazy(lambda m: exec("from classed_one import value, other", space))
        self.assertEqual((space["value"], space["other"]), (3, [1]))

    def test_lazy_loader_star(self):
        space = {}
        self.lazy(lambda m: exec("from classed_one import *", space))
        self.assertEqual((space["value"], space["loaded"]), (3, "classed_one"))


if __name__ == "__main__":
    unittest.main()
