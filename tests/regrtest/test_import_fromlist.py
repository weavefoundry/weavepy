"""``from module import name``: what the import system asks a module for, and
where it looks for a submodule of that name."""

import os
import subprocess
import sys
import tempfile
import textwrap
import types
import unittest


class FromListTest(unittest.TestCase):
    """The modules of these tests are files in a directory of their own."""

    def setUp(self):
        self.modules = dict(sys.modules)
        self.path = list(sys.path)
        self.meta_path = list(sys.meta_path)
        self.directory = tempfile.TemporaryDirectory()
        self.root = self.directory.name
        sys.path.insert(0, self.root)

    def tearDown(self):
        for name in set(sys.modules) - set(self.modules):
            del sys.modules[name]
        sys.path[:] = self.path
        sys.meta_path[:] = self.meta_path
        self.directory.cleanup()

    def write(self, name, source):
        path = os.path.join(self.root, *name.split("/"))
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "w", encoding="utf-8") as f:
            f.write(textwrap.dedent(source))
        import importlib

        importlib.invalidate_caches()

    def test_getattr_of_a_module_is_asked_for_the_path_first(self):
        self.write("fl_mod.py", """
            log = []
            def __getattr__(name):
                log.append(name)
                if name == "x":
                    return 1
                raise AttributeError(name)
            """)
        from fl_mod import x
        import fl_mod

        self.assertEqual(x, 1)
        self.assertEqual(fl_mod.log, ["__path__", "x"])
        with self.assertRaises(ImportError) as caught:
            from fl_mod import y
        self.assertNotIsInstance(caught.exception, ModuleNotFoundError)
        self.assertEqual(caught.exception.name, "fl_mod")
        self.assertEqual(fl_mod.log, ["__path__", "x", "__path__", "y"])

    def test_getattr_of_a_package_is_asked_before_the_disk(self):
        self.write("fl_pkg/__init__.py", """
            log = []
            def __getattr__(name):
                log.append(name)
                if name == "both":
                    return "attribute"
                raise AttributeError(name)
            """)
        self.write("fl_pkg/sub.py", "value = 3\n")
        self.write("fl_pkg/both.py", "raise RuntimeError('not imported')\n")
        from fl_pkg import sub
        import fl_pkg

        self.assertEqual(sub.value, 3)
        self.assertEqual(fl_pkg.log, ["sub"])
        from fl_pkg import both

        self.assertEqual(both, "attribute")
        self.assertNotIn("fl_pkg.both", sys.modules)

    def test_other_errors_of_getattr_pass_through(self):
        self.write("fl_err.py", """
            def __getattr__(name):
                raise KeyError(name)
            """)
        with self.assertRaises(KeyError) as caught:
            from fl_err import anything
        self.assertEqual(caught.exception.args, ("__path__",))

    def test_a_plain_module_has_no_submodules_to_look_for(self):
        self.write("fl_plain.py", "a = 1\n")
        asked = []

        class Finder:
            @staticmethod
            def find_spec(name, path=None, target=None):
                asked.append(name)
                return None

        import fl_plain
        sys.meta_path.insert(0, Finder)
        with self.assertRaises(ImportError):
            from fl_plain import late
        self.assertEqual(asked, [])
        # Without a package, the names aren't even read.
        for names in (["nope"], [1], ["*"], (None,)):
            self.assertIs(__import__("fl_plain", {}, {}, names), fl_plain)

    def test_names_of_a_package_must_be_strings(self):
        self.write("fl_str/__init__.py", "")
        with self.assertRaisesRegex(TypeError, "must be str, not int"):
            __import__("fl_str", {}, {}, [1])

    def test_a_submodule_already_there(self):
        self.write("fl_there.py", "")
        import fl_there

        placed = types.ModuleType("fl_there.sub")
        sys.modules["fl_there.sub"] = placed
        from fl_there import sub

        self.assertIs(sub, placed)

    def test_a_class_with_a_path(self):
        class Package(types.ModuleType):
            __path__ = []

            @property
            def lazy(self):
                return "made"

        sys.modules["fl_class"] = Package("fl_class")
        from fl_class import lazy

        self.assertEqual(lazy, "made")
        with self.assertRaises(ImportError):
            from fl_class import missing

    def test_submodules_are_found_where_the_path_says(self):
        self.write("fl_moved/__init__.py", """
            import os
            __path__ = [os.path.join(os.path.dirname(os.path.dirname(
                __file__)), "elsewhere")]
            """)
        self.write("fl_moved/sub.py", "place = 'package'\n")
        self.write("elsewhere/sub.py", "place = 'elsewhere'\n")
        self.write("elsewhere/deep/__init__.py", "place = 'deep'\n")
        self.write("elsewhere/deep.py", "place = 'the module beside it'\n")
        self.write("elsewhere/portion/leaf.py", "place = 'leaf'\n")
        from fl_moved import sub, deep
        from fl_moved.portion import leaf

        self.assertEqual((sub.place, deep.place, leaf.place),
                         ("elsewhere", "deep", "leaf"))
        self.assertTrue(hasattr(sys.modules["fl_moved.portion"], "__path__"))

    def test_a_name_spelled_otherwise_is_not_found(self):
        self.write("fl_case/__init__.py", "")
        self.write("fl_case/Upper.py", "")
        self.write("fl_case/Nested/__init__.py", "")
        self.write("fl_case/Portion/x.py", "")
        for name in ("upper", "nested", "portion"):
            with self.subTest(name), self.assertRaises(ModuleNotFoundError):
                __import__("fl_case." + name)

    def test_what_a_replaced_import_is_given(self):
        import builtins

        self.write("fl_seen.py", """
            import colorsys
            def f():
                import colorsys
            class C:
                import colorsys
                mark = 1
            f()
            """)
        real = builtins.__import__
        calls = []

        def replaced(*args):
            if args[0] == "colorsys":
                calls.append(args[1:3])
            return real(*args)

        builtins.__import__ = replaced
        try:
            import fl_seen
        finally:
            builtins.__import__ = real
        (g1, l1), (g3, l3), (g2, l2) = calls
        names = vars(fl_seen)
        self.assertTrue(g1 is g2 is g3 is l1 is names)
        self.assertIsNone(l2)
        self.assertEqual(l3["__qualname__"], "C")

    def test_no_import_in_the_classes_of_these_modules(self):
        # (What tracks imports by a module's `__name__`, as click's tests do,
        # finds none in the namespace of a class.)
        done = subprocess.run([sys.executable, "-c", textwrap.dedent("""
            import builtins, sys
            for name in ("collections", "_collections", "queue", "_queue",
                         "threading", "_threading_local", "subprocess"):
                sys.modules.pop(name, None)
            real = builtins.__import__
            odd = []
            def replaced(name, globals=None, locals=None, fromlist=(), level=0):
                if locals is not None and "__name__" not in locals:
                    odd.append((name, locals.get("__qualname__")))
                return real(name, globals, locals, fromlist, level)
            builtins.__import__ = replaced
            import collections, queue, threading, subprocess, _threading_local
            builtins.__import__ = real
            print(odd)
            """)], capture_output=True, text=True, check=True)
        self.assertEqual(done.stdout.strip(), "[]")

    def test_a_script_beside_which_a_module_shadows_the_standard_one(self):
        self.write("script.py", """
            import colorsys, this_is_new
            print(colorsys.MARK, this_is_new.MARK)
            """)
        self.write("colorsys.py", "MARK = 'mine'\n")
        self.write("this_is_new.py", "MARK = 'new'\n")
        done = subprocess.run(
            [sys.executable, os.path.join(self.root, "script.py")],
            capture_output=True, text=True, check=True)
        self.assertEqual(done.stdout.split(), ["mine", "new"])


if __name__ == "__main__":
    unittest.main()
