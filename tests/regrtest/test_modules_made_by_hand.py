"""Modules that types.ModuleType and importlib make are like imported ones."""

import codecs
import copy
import gc
import importlib
import importlib.util
import lzma
import multiprocessing
import os
import pickle
import select
import symtable
import subprocess
import sys
import tempfile
import types
import unittest
import weakref


class ModuleTypeTests(unittest.TestCase):
    def test_a_new_module(self):
        m = types.ModuleType("spam", "eggs")
        self.assertIs(type(m), types.ModuleType)
        self.assertEqual(
            vars(m),
            {"__name__": "spam", "__doc__": "eggs", "__package__": None,
             "__loader__": None, "__spec__": None})
        self.assertIsNone(m.__spec__)
        self.assertIs(m.__dict__, vars(m))
        self.assertEqual(repr(m), "<module 'spam'>")
        self.assertIsNone(types.ModuleType("spam").__doc__)

    def test_arguments(self):
        self.assertEqual(types.ModuleType(name="a", doc="b").__doc__, "b")
        self.assertEqual(types.ModuleType("a", doc="b").__doc__, "b")
        for args, kwargs in [((), {}), ((1,), {}), ((None,), {}),
                             (("a", "b", "c"), {}), (("a",), {"name": "b"}),
                             (("a",), {"other": 1}), ((), {"doc": "b"})]:
            with self.assertRaises(TypeError):
                types.ModuleType(*args, **kwargs)

    def test_a_name_of_a_subclass_of_str(self):
        class S(str):
            pass

        self.assertIs(type(types.ModuleType(S("a")).__name__), S)

    def test_attributes(self):
        m = types.ModuleType("spam")

        def rounds(m):
            for i in range(300):
                m.x = i
                self.assertEqual(m.x, i)
                self.assertEqual(getattr(m, "x", None), i)
                self.assertTrue(hasattr(m, "x"))
                del m.x
                self.assertFalse(hasattr(m, "x"))
                self.assertIsNone(getattr(m, "x", None))

        rounds(m)
        with self.assertRaises(AttributeError) as cm:
            m.missing
        self.assertEqual(str(cm.exception),
                         "module 'spam' has no attribute 'missing'")
        m.__name__ = "ham"
        with self.assertRaises(AttributeError) as cm:
            m.missing
        self.assertEqual(str(cm.exception),
                         "module 'ham' has no attribute 'missing'")
        with self.assertRaises(AttributeError) as cm:
            del m.missing
        self.assertEqual(str(cm.exception),
                         "'module' object has no attribute 'missing'")
        del m.__name__
        with self.assertRaises(AttributeError) as cm:
            m.missing
        self.assertEqual(str(cm.exception),
                         "module has no attribute 'missing'")

    def test_what_was_deleted_stays_so(self):
        def spec(module):
            return module.__spec__

        for name in "__spec__", "__loader__", "__package__", "__name__":
            m = types.ModuleType("gone")
            for _ in range(300):
                getattr(m, name), spec(m)
            delattr(m, name)
            self.assertNotIn(name, vars(m))
            self.assertFalse(hasattr(m, name))
            with self.assertRaises(AttributeError):
                getattr(m, name)
            with self.assertRaises(AttributeError):
                delattr(m, name)
            self.assertEqual(getattr(m, name, 5), 5)
            expected = "?" if name == "__name__" else "gone"
            self.assertEqual(repr(m), "<module %r>" % expected)
        m = types.ModuleType("gone")
        del m.__spec__
        with self.assertRaisesRegex(AttributeError, "'gone'.*'__spec__'"):
            spec(m)
        sys.modules["gone"] = m
        try:
            with self.assertRaisesRegex(ValueError, "is not set"):
                importlib.util.find_spec("gone")
        finally:
            del sys.modules["gone"]

    def test_the_dictionary_is_read_only(self):
        class Sub(types.ModuleType):
            pass

        for m in types.ModuleType("m"), Sub("m"), sys:
            for _ in range(300):
                with self.assertRaisesRegex(AttributeError,
                                            "^readonly attribute"):
                    m.__dict__ = {}
            with self.assertRaisesRegex(AttributeError, "^readonly attribute"):
                del m.__dict__

    def test_a_getattr_of_its_own(self):
        m = types.ModuleType("spam")
        self.assertIsNone(getattr(m, "x", None))
        m.__getattr__ = lambda name: name.upper()
        self.assertEqual(m.x, "X")
        self.assertEqual(getattr(m, "x", None), "X")
        m.__dir__ = lambda: ["one", "two"]
        self.assertEqual(dir(m), ["one", "two"])

    def test_initialized_again(self):
        m = types.ModuleType("spam")
        m.x = 1
        m.__init__("ham", "doc")
        self.assertEqual((m.__name__, m.__doc__, m.x), ("ham", "doc", 1))
        n = types.ModuleType.__new__(types.ModuleType)
        self.assertIs(type(n), types.ModuleType)
        n.__init__("later")
        self.assertEqual(n.__name__, "later")

    def test_subclasses(self):
        class Sub(types.ModuleType):
            y = 2

            @property
            def z(self):
                return self.__name__ + "!"

        s = Sub("sub")
        self.assertIs(type(s), Sub)
        self.assertEqual((s.y, s.z), (2, "sub!"))
        self.assertIsInstance(s, types.ModuleType)

    def test_another_class(self):
        class Sub(types.ModuleType):
            @property
            def z(self):
                return 1

        for _ in range(20):
            m = types.ModuleType("spam")
            self.assertIs(type(m), types.ModuleType)
            self.assertFalse(hasattr(m, "z"))
            m.__class__ = Sub
            self.assertIs(type(m), Sub)
            self.assertEqual(m.z, 1)
            del m
        self.assertIs(type(types.ModuleType("m")), types.ModuleType)

    def test_life(self):
        m = types.ModuleType("spam")
        r = weakref.ref(m)
        self.assertIs(r(), m)
        exec("def f(): return f", m.__dict__)
        self.assertIs(m.f(), m.f)
        m.me = m
        self.assertTrue(gc.is_tracked(m))
        del m
        gc.collect()
        self.assertIsNone(r())

    def test_a_dictionary_that_outlives_its_module(self):
        m = types.ModuleType("spam")
        d = m.__dict__
        exec("x = 1\ndef f(): return x", d)
        f = m.f
        del m
        gc.collect()
        self.assertEqual(f(), 1)
        self.assertEqual(d["x"], 1)

    def test_copy_and_pickle(self):
        m = types.ModuleType("spam")
        with self.assertRaises(TypeError):
            pickle.dumps(m)
        with self.assertRaises(TypeError):
            copy.copy(m)

    def test_in_sys_modules(self):
        name = "module_made_by_hand"
        m = types.ModuleType(name)
        m.a = 1
        m.__all__ = ["a"]
        sys.modules[name] = m
        try:
            import module_made_by_hand
            self.assertIs(module_made_by_hand, m)
            from module_made_by_hand import a
            self.assertEqual(a, 1)
            with self.assertRaises(ImportError):
                from module_made_by_hand import b
            ns = {}
            exec(f"from {name} import *", ns)
            self.assertEqual(ns["a"], 1)
            self.assertIs(importlib.import_module(name), m)
        finally:
            del sys.modules[name]


class ImportlibTests(unittest.TestCase):
    def test_import_module_first(self):
        # Generic classes need this module's insides.
        code = ("import importlib, sys\n"
                "importlib.import_module('_typing')\n"
                "class A[T]: pass\n"
                "type X = int\n"
                "import typing\n"
                "print(A.__type_params__, X.__value__.__name__)\n")
        r = subprocess.run([sys.executable, "-c", code],
                           capture_output=True, text=True)
        self.assertEqual(r.stdout.split(), ["(T,)", "int"], r.stderr)

    def test_files(self):
        with tempfile.TemporaryDirectory() as d:
            os.mkdir(os.path.join(d, "hand_pkg"))
            for path, text in [("hand_one.py", "x = 1\n"),
                               ("hand_pkg/__init__.py", "y = 2\n"),
                               ("hand_pkg/sub.py", "z = 3\n")]:
                with open(os.path.join(d, path), "w") as f:
                    f.write(text)
            sys.path.insert(0, d)
            try:
                importlib.invalidate_caches()
                one = importlib.import_module("hand_one")
                sub = importlib.import_module("hand_pkg.sub")
                import hand_pkg
                self.assertIs(hand_pkg.sub, sub)
                self.assertEqual((one.x, hand_pkg.y, sub.z), (1, 2, 3))
                self.assertEqual(sub.__package__, "hand_pkg")
                self.assertEqual(one.__spec__.name, "hand_one")
                self.assertIn("hand_one", repr(one))
                self.assertIs(importlib.reload(one), one)
                spec = importlib.util.spec_from_file_location(
                    "hand_two", os.path.join(d, "hand_one.py"))
                two = importlib.util.module_from_spec(spec)
                self.assertFalse(hasattr(two, "x"))
                spec.loader.exec_module(two)
                self.assertEqual(two.x, 1)
                self.assertEqual(two.__file__, one.__file__)
            finally:
                sys.path.remove(d)
                for name in list(sys.modules):
                    if name.startswith("hand_"):
                        del sys.modules[name]

    def test_built_in_modules_have_names(self):
        code = (
            "import sys, warnings\n"
            "warnings.simplefilter('ignore')\n"
            "from unittest import mock\n"
            "for name in sys.builtin_module_names:\n"
            "    try:\n"
            "        __import__(name)\n"
            "    except ImportError:\n"
            "        pass\n"
            "for name, module in list(sys.modules.items()):\n"
            "    if isinstance(module, type(sys)):\n"
            "        for key in '__name__', '__doc__', '__package__':\n"
            "            if key not in vars(module):\n"
            "                print(name, key)\n"
        )
        done = subprocess.run([sys.executable, "-c", code],
                              capture_output=True, text=True)
        self.assertEqual((done.stdout, done.stderr), ("", ""))


class ConstantTests(unittest.TestCase):
    def test_byte_order_mark(self):
        self.assertEqual(codecs.BOM, codecs.BOM_UTF16)

    def test_lzma_presets(self):
        self.assertEqual(lzma.PRESET_EXTREME, 1 << 31)
        data = b"abc" * 1000
        for preset in range(10):
            packed = lzma.compress(data, preset=preset | lzma.PRESET_EXTREME)
            self.assertEqual(lzma.decompress(packed), data)

    def test_symbol_table_types(self):
        kind = symtable.symtable("x = 1", "?", "exec").get_type()
        self.assertIs(kind, symtable.SymbolTableType.MODULE)
        self.assertEqual(kind, "module")
        self.assertEqual(symtable.SymbolTableType("class").name, "CLASS")

    @unittest.skipUnless(os.name == "posix", "POSIX only")
    def test_posix_values(self):
        self.assertGreaterEqual(select.PIPE_BUF, 512)
        self.assertEqual(os.defpath, "/bin:/usr/bin")

    def test_start_method(self):
        method = multiprocessing.get_start_method(allow_none=False)
        if sys.platform in ("win32", "darwin"):
            self.assertEqual(method, "spawn")
        elif sys.platform == "linux":
            self.assertEqual(method, "forkserver")


@unittest.skipUnless(hasattr(os, "copy_file_range"), "os.copy_file_range")
class CopyFileRangeTests(unittest.TestCase):
    def test_copies(self):
        with tempfile.TemporaryFile() as a, tempfile.TemporaryFile() as b:
            a.write(b"0123456789")
            a.flush()
            a.seek(0)
            fa, fb = a.fileno(), b.fileno()
            try:
                self.assertEqual(os.copy_file_range(fa, fb, 4), 4)
            except OSError as e:
                self.skipTest(str(e))
            self.assertEqual(os.lseek(fa, 0, os.SEEK_CUR), 4)
            self.assertEqual(
                os.copy_file_range(src=fa, dst=fb, count=100, offset_src=8,
                                   offset_dst=0), 2)
            self.assertEqual(os.lseek(fa, 0, os.SEEK_CUR), 4)
            b.seek(0)
            self.assertEqual(b.read(), b"8923")
            self.assertEqual(os.copy_file_range(fa, fb, 100, 10), 0)

    def test_errors(self):
        with self.assertRaises(ValueError):
            os.copy_file_range(0, 1, -1)
        with self.assertRaises(TypeError):
            os.copy_file_range(0, 1)
        with self.assertRaises(TypeError):
            os.copy_file_range("a", 1, 1)
        with self.assertRaises(OSError):
            os.copy_file_range(1 << 20, 1 << 20, 1)


if __name__ == "__main__":
    unittest.main()
