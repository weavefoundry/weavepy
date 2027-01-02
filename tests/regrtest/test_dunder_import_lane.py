"""Direct ``__import__`` calls, module specs and module dunder reads.

Compiled code answers ``__import__(name, ...)`` of an already imported
module from the import cache, natively loaded modules' specs carry
``_initializing = False`` as CPython's ``_load_unlocked`` leaves them, and
``getattr(module, "__dunder__", default)`` reads a dunder the module's
dictionary holds in place. Each case runs hot enough to compile and must
agree with the full import and attribute paths.
"""

import builtins
import importlib
import json
import os
import os.path
import subprocess
import sys
import types
import unittest

N = 3000


class DirectImportTests(unittest.TestCase):
    def test_plain_and_dotted(self):
        def run():
            out = []
            for _ in range(N):
                out.append(__import__("os"))
                out.append(__import__("os.path"))
            return out

        out = run()
        self.assertTrue(all(m is os for m in out))

    def test_fromlist_forms(self):
        def run(fromlist):
            last = None
            for _ in range(N):
                last = __import__("os.path", None, None, fromlist)
            return last

        self.assertIs(run(["sep"]), os.path)
        self.assertIs(run(("sep", "join")), os.path)
        self.assertIs(run([]), os)
        self.assertIs(run(()), os)
        self.assertIs(run(None), os)

    def test_fromlist_loads_submodule(self):
        # A from-list name the package's dict doesn't hold may be a
        # submodule: the full import loads it.
        name = "json.tool"
        sys.modules.pop(name, None)
        if hasattr(json, "tool"):
            del json.tool

        def run():
            last = None
            for _ in range(N):
                last = __import__("json", None, None, ["tool"])
            return last

        self.assertIs(run(), json)
        self.assertIn(name, sys.modules)
        self.assertIs(json.tool, sys.modules[name])

    def test_sys_modules_entry_changes(self):
        name = "_dunder_import_lane_fake"
        first = types.ModuleType(name)
        second = object()
        found = []
        try:
            for i in range(N):
                sys.modules[name] = first if i % 2 == 0 else second
                found.append(__import__(name))
        finally:
            sys.modules.pop(name, None)
        self.assertTrue(all(m is first for m in found[0::2]))
        self.assertTrue(all(m is second for m in found[1::2]))

    def test_none_entry_raises(self):
        name = "_dunder_import_lane_blocked"
        sys.modules[name] = None
        try:
            raised = 0
            for _ in range(N):
                try:
                    __import__(name)
                except ModuleNotFoundError:
                    raised += 1
            self.assertEqual(raised, N)
        finally:
            sys.modules.pop(name, None)

    def test_errors(self):
        def run(*args, **kwargs):
            caught = []
            for _ in range(N):
                try:
                    __import__(*args, **kwargs)
                except Exception as e:
                    caught.append(type(e))
            return set(caught)

        self.assertEqual(run(42), {TypeError})
        self.assertEqual(run(""), {ValueError})
        self.assertEqual(run("os", None, None, None, -1), {ValueError})
        self.assertEqual(run("os", None, None, None, 1), {TypeError})
        self.assertEqual(run("os", [], None, None, 1), {TypeError})
        self.assertEqual(run("os", level=1), {KeyError})

    def test_original_builtin_skips_replacement(self):
        original = builtins.__import__
        calls = []

        def hook(*args, **kwargs):
            calls.append(args[0])
            return original(*args, **kwargs)

        builtins.__import__ = hook
        try:
            found = [original("os") for _ in range(N)]
            import json as again
        finally:
            builtins.__import__ = original
        self.assertTrue(all(m is os for m in found))
        self.assertIs(again, json)
        self.assertEqual(calls, ["json"])

    def test_audit_event_only_on_load(self):
        # CPython raises the `import` audit event in `import_find_and_load`:
        # for a module it loads, not for one `sys.modules` already holds.
        code = (
            "import sys\n"
            "seen = []\n"
            "sys.addaudithook(lambda e, a: seen.append(a[0]) if e == 'import' else None)\n"
            "def run():\n"
            "    for _ in range(3000):\n"
            "        __import__('os')\n"
            "        import os\n"
            "        from os import path\n"
            "run()\n"
            "import colorsys\n"
            "import colorsys\n"
            "sys.modules['_audit_blocked'] = None\n"
            "try:\n"
            "    import _audit_blocked\n"
            "except ImportError:\n"
            "    pass\n"
            "print(seen.count('os'), seen.count('colorsys'), seen.count('_audit_blocked'))\n"
        )
        out = subprocess.run(
            [sys.executable, "-c", code], capture_output=True, text=True, check=True
        )
        self.assertEqual(out.stdout.split(), ["0", "1", "1"])


class SpecInitializingTests(unittest.TestCase):
    def test_loaded_modules_are_not_initializing(self):
        for module in (os, json, importlib, unittest):
            spec = module.__spec__
            self.assertIs(spec._initializing, False, module.__name__)

    def test_import_module_in_a_loop(self):
        def run():
            last = None
            for _ in range(N):
                last = importlib.import_module("os")
                importlib.import_module("os.path")
            return last

        self.assertIs(run(), os)

    def test_import_module_after_removal(self):
        name = "_dunder_import_lane_mod"
        mod = types.ModuleType(name)
        mod.__spec__ = importlib.machinery.ModuleSpec(name, None)
        sys.modules[name] = mod
        try:
            found = [importlib.import_module(name) for _ in range(N)]
        finally:
            sys.modules.pop(name, None)
        self.assertTrue(all(m is mod for m in found))
        with self.assertRaises(ModuleNotFoundError):
            importlib.import_module(name)


class ModuleDunderGetattrTests(unittest.TestCase):
    def test_spec_and_loader(self):
        def read(m):
            return getattr(m, "__spec__", None), getattr(m, "__loader__", None)

        for _ in range(N):
            spec, loader = read(os)
        self.assertIs(spec, os.__spec__)
        self.assertIs(loader, os.__loader__)

    def test_stored_dunder_then_removed(self):
        m = types.ModuleType("_dunder_import_lane_attrs")
        m.__custom__ = 3

        def read():
            return getattr(m, "__custom__", None)

        self.assertEqual([read() for _ in range(N)], [3] * N)
        del m.__custom__
        self.assertEqual([read() for _ in range(N)], [None] * N)

    def test_module_getattr_hook_for_dunders(self):
        m = types.ModuleType("_dunder_import_lane_hook")
        m.__getattr__ = lambda name: "hooked " + name

        def read():
            return getattr(m, "__other__", None), getattr(m, "plain", None)

        for _ in range(N):
            got = read()
        self.assertEqual(got, ("hooked __other__", "hooked plain"))

    def test_module_dict_and_class(self):
        m = types.ModuleType("_dunder_import_lane_dict")

        def read():
            return getattr(m, "__dict__", None), getattr(m, "__class__", None)

        for _ in range(N):
            d, c = read()
        self.assertIs(d, vars(m))
        self.assertIs(c, types.ModuleType)


if __name__ == "__main__":
    unittest.main()
