"""Relative imports made inside functions, over and over: what they bind, and
that a change of the package, the module, or ``sys.modules`` is heard."""

import importlib
import os
import sys
import tempfile
import unittest
import warnings

ROUNDS = 300

FILES = {
    "__init__.py": "",
    "mod.py": "Y = 1\n",
    "sub/__init__.py": "",
    "sub/leaf.py": "Z = 1\n",
    "sub/late.py": "W = 1\n",
    "sub/fns.py": """
def near():
    from .leaf import Z
    return Z

def up():
    from ..mod import Y
    return Y

def module():
    from . import leaf
    return leaf

def up_module():
    from .. import mod
    return mod

def submodule():
    from . import late
    return late

def missing():
    from .leaf import nothing
    return nothing

def no_module():
    from .absent import x
    return x

def too_far():
    from ....mod import Y
    return Y
""",
}


class Relative(unittest.TestCase):
    NAME = "relative_imports_in_functions_pkg"

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        top = os.path.join(self.tmp.name, self.NAME)
        os.makedirs(os.path.join(top, "sub"))
        for name, text in FILES.items():
            path = os.path.join(top, *name.split("/"))
            with open(path, "w", encoding="ascii") as f:
                f.write(text)
        sys.path.insert(0, self.tmp.name)
        self.addCleanup(sys.path.remove, self.tmp.name)
        self.addCleanup(self.forget)
        importlib.invalidate_caches()
        self.fns = importlib.import_module(self.NAME + ".sub.fns")

    def forget(self):
        for name in [n for n in sys.modules if n.startswith(self.NAME)]:
            del sys.modules[name]

    def test_bound(self):
        f = self.fns
        for _ in range(ROUNDS):
            self.assertEqual((f.near(), f.up()), (1, 1))
            self.assertEqual(f.module().__name__, self.NAME + ".sub.leaf")
            self.assertEqual(f.up_module().__name__, self.NAME + ".mod")
            self.assertEqual(f.submodule().W, 1)

    def test_changes_heard(self):
        f = self.fns
        for i in range(ROUNDS):
            self.assertEqual(f.near(), 1 if i == 0 else i - 1)
            f.module().Z = i
        leaf = f.module()
        other = type(sys)("other")
        other.Z = "other"
        for _ in range(ROUNDS):
            sys.modules[self.NAME + ".sub.leaf"] = other
            self.assertEqual(f.near(), "other")
            sys.modules[self.NAME + ".sub.leaf"] = leaf
            self.assertEqual(f.near(), ROUNDS - 1)
        del sys.modules[self.NAME + ".sub.leaf"]
        self.assertEqual(f.near(), 1)

    def test_package_changed(self):
        f = self.fns
        for _ in range(ROUNDS):
            f.up()
        with warnings.catch_warnings(record=True) as seen:
            warnings.simplefilter("always")
            f.__package__ = self.NAME + ".sub.deeper"
            f.__dict__["__spec__"] = None
            for _ in range(ROUNDS):
                self.assertRaises(ImportError, f.up)
            f.__package__ = 5
            for _ in range(ROUNDS):
                self.assertRaises(TypeError, f.up)
        self.assertEqual(seen, [])

    def test_package_and_spec_disagree(self):
        f = self.fns
        for _ in range(ROUNDS):
            f.near()
        f.__package__ = self.NAME
        sys.modules[self.NAME + ".leaf"] = f.module.__globals__["near"]
        with warnings.catch_warnings():
            warnings.simplefilter("error")
            for _ in range(ROUNDS):
                self.assertRaises(DeprecationWarning, f.near)

    def test_errors(self):
        f = self.fns
        for _ in range(ROUNDS):
            self.assertRaises(ImportError, f.missing)
            self.assertRaises(ModuleNotFoundError, f.no_module)
            with self.assertRaisesRegex(ImportError, "beyond top-level"):
                f.too_far()


if __name__ == "__main__":
    unittest.main()
