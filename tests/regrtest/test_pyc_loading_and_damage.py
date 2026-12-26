"""Modules imported from their .pyc files: what the files hold, files cut
short, patched, moved or left without their source, and functions whose code
is first looked at long after the import."""

import dis
import importlib
import importlib.util
import inspect
import marshal
import os
import py_compile
import shutil
import subprocess
import sys
import tempfile
import traceback
import types
import unittest

SOURCE = '''\
"""A module."""
import sys

LIMIT = 41
NAMES = ("alpha", "beta", 3.5, b"raw", None, frozenset({"x", "y"}))


def plain(a, b=2, *args, c, d=4, **kw):
    """Plain doc."""
    return a, b, args, c, d, kw, "constant-one"


def fails(x):
    y = x + 1
    raise ValueError(y)


def nested(n):
    total = 0

    def add(k):
        nonlocal total
        total += k
        return [j for j in range(k) if j % 2]

    try:
        return [add(i) for i in range(n)], total
    finally:
        total = 0


def gen(n):
    for i in range(n):
        yield i * LIMIT


async def coro():
    return 5


class Thing:
    """Thing doc."""
    kind: str = "thing"

    def method(self, value=(1, 2)):
        return self.kind, value

    @property
    def upper(self):
        return self.kind.upper()

    class Inner:
        def deep(self):
            return lambda q: (q, self.__class__.__qualname__)


def generic[T](x: T) -> T:
    return x


def where():
    return sys._getframe().f_code.co_filename
'''


class PycTest(unittest.TestCase):
    count = 0

    def setUp(self):
        self.dir = os.path.realpath(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.dir, True)
        sys.path.insert(0, self.dir)
        self.addCleanup(sys.path.remove, self.dir)
        was = sys.dont_write_bytecode
        sys.dont_write_bytecode = False
        self.addCleanup(setattr, sys, "dont_write_bytecode", was)

    def write(self, source=SOURCE, name=None):
        if name is None:
            PycTest.count += 1
            name = "pyc_case_%d" % PycTest.count
        path = os.path.join(self.dir, name + ".py")
        with open(path, "w") as f:
            f.write(source)
        self.addCleanup(sys.modules.pop, name, None)
        return name, path

    def fresh(self, name):
        sys.modules.pop(name, None)
        importlib.invalidate_caches()
        return importlib.import_module(name)

    def cached(self, path):
        return importlib.util.cache_from_source(path)

    def check(self, m, path):
        self.assertEqual(m.__doc__, "A module.")
        self.assertEqual(
            m.NAMES, ("alpha", "beta", 3.5, b"raw", None, frozenset("xy"))
        )
        self.assertEqual(
            m.plain(1, 5, 6, c=7, e=8),
            (1, 5, (6,), 7, 4, {"e": 8}, "constant-one"),
        )
        self.assertEqual(m.plain.__doc__, "Plain doc.")
        self.assertEqual(
            str(inspect.signature(m.plain)), "(a, b=2, *args, c, d=4, **kw)"
        )
        self.assertEqual(m.nested(4), ([[], [], [1], [1]], 6))
        self.assertEqual(list(m.gen(3)), [0, 41, 82])
        with self.assertRaises(StopIteration) as e:
            m.coro().send(None)
        self.assertEqual(e.exception.value, 5)
        t = m.Thing()
        self.assertEqual((t.method(), t.upper), (("thing", (1, 2)), "THING"))
        self.assertEqual(m.Thing.Inner().deep()(1), (1, "Thing.Inner"))
        self.assertEqual(m.generic(3), 3)
        self.assertEqual(m.generic.__type_params__[0].__name__, "T")
        self.assertEqual(m.where(), path)
        try:
            m.fails(1)
        except ValueError as e:
            last = traceback.extract_tb(e.__traceback__)[-1]
            self.assertEqual(
                (last.filename, last.name, last.lineno, last.line),
                (path, "fails", 15, "raise ValueError(y)"),
            )
            self.assertEqual((last.colno, last.end_colno), (4, 23))
        for code in walk(m.plain.__code__):
            self.assertEqual(code.co_filename, path)

    def test_first_and_warm(self):
        name, path = self.write()
        self.check(self.fresh(name), path)
        self.assertTrue(os.path.exists(self.cached(path)))
        for _ in range(3):
            self.check(self.fresh(name), path)

    def test_contents(self):
        name, path = self.write()
        self.fresh(name)
        with open(self.cached(path), "rb") as f:
            data = f.read()
            f.seek(16)
            loaded = marshal.load(f)
        self.assertEqual(data[:4], importlib.util.MAGIC_NUMBER)
        for code in (marshal.loads(data[16:]), marshal.loads(memoryview(data)[16:]),
                     loaded):
            self.assertIsInstance(code, types.CodeType)
            want = compile(SOURCE, path, "exec", dont_inherit=True)
            self.assertEqual(code, want)
            self.assertEqual(
                [c.co_qualname for c in walk(code)],
                [c.co_qualname for c in walk(want)],
            )
            for a, b in zip(walk(code), walk(want)):
                self.assertEqual(a.co_code, b.co_code)
                self.assertEqual(a.co_names, b.co_names)
                self.assertEqual(a.co_varnames, b.co_varnames)
                self.assertEqual(a.co_flags, b.co_flags)
                self.assertEqual(list(a.co_lines()), list(b.co_lines()))
                self.assertEqual(list(a.co_positions()), list(b.co_positions()))
                self.assertEqual(a.co_exceptiontable, b.co_exceptiontable)
                self.assertEqual(a.co_filename, path)
            # The value alone, dumped again, is the value alone.
            again = marshal.dumps(code)
            self.assertEqual(marshal.loads(again), code)
            self.assertTrue(data[16:].startswith(again[:1]))
        with self.assertRaises(ValueError):
            marshal.loads(data[16:], allow_code=False)

    def test_written_by_py_compile(self):
        for mode in py_compile.PycInvalidationMode:
            name, path = self.write()
            cached = py_compile.compile(path, invalidation_mode=mode)
            self.assertEqual(cached, self.cached(path))
            before = os.stat(cached).st_mtime_ns
            self.check(self.fresh(name), path)
            self.assertEqual(os.stat(cached).st_mtime_ns, before)

    def test_moved(self):
        # The code names the file it's imported as, not the one it was
        # compiled as.
        name, path = self.write()
        cached = self.cached(path)
        os.makedirs(os.path.dirname(cached), exist_ok=True)
        py_compile.compile(path, cfile=cached, dfile="elsewhere/orig.py")
        with open(cached, "rb") as f:
            code = marshal.loads(f.read()[16:])
        self.assertEqual({c.co_filename for c in walk(code)}, {"elsewhere/orig.py"})
        self.check(self.fresh(name), path)

    def test_sourceless(self):
        name, path = self.write()
        moved = os.path.join(self.dir, name + ".pyc")
        py_compile.compile(path, cfile=moved)
        os.remove(path)
        m = self.fresh(name)
        self.assertEqual(m.nested(3)[1], 3)
        self.assertEqual(m.__file__, moved)
        self.assertEqual(m.where(), path)

    def test_stale(self):
        name, path = self.write()
        self.fresh(name)
        self.write(SOURCE.replace("LIMIT = 41", "LIMIT = 4100"), name)
        self.assertEqual(self.fresh(name).LIMIT, 4100)
        self.assertEqual(self.fresh(name).LIMIT, 4100)

    def test_cut_short(self):
        name, path = self.write()
        self.fresh(name)
        cached = self.cached(path)
        with open(cached, "rb") as f:
            data = f.read()
        # Without what follows the marshal data, the file is whole.
        whole = data[:16] + marshal.dumps(marshal.loads(data[16:]))
        with open(cached, "wb") as f:
            f.write(whole)
        self.check(self.fresh(name), path)
        # Cut anywhere past the marshal data, it still loads.
        for cut in (1, 7, 31, 32, 33, 1000):
            if len(data) - cut >= len(whole):
                with open(cached, "wb") as f:
                    f.write(data[:-cut])
                self.check(self.fresh(name), path)
        for cut in (17, 40, len(whole) // 2):
            with open(cached, "wb") as f:
                f.write(whole[:cut])
            with self.assertRaises((EOFError, ValueError, TypeError)):
                self.fresh(name)

    def test_patched(self):
        # Code changed where any reader looks for it runs as changed.
        name, path = self.write()
        self.fresh(name)
        cached = self.cached(path)
        with open(cached, "rb") as f:
            data = f.read()
        at = data.index(b"constant-one")
        data = data[:at] + b"constant-two" + data[at + 12:]
        with open(cached, "wb") as f:
            f.write(data)
        self.assertEqual(self.fresh(name).plain(1, c=1)[-1], "constant-two")
        self.assertEqual(
            [k for c in walk(marshal.loads(data[16:])) for k in c.co_consts
             if isinstance(k, str) and k.startswith("constant-")],
            ["constant-two"],
        )

    def test_code_first_seen_late(self):
        name, path = self.write()
        self.fresh(name)
        m = self.fresh(name)
        os.remove(self.cached(path))
        code = m.nested.__code__
        self.assertEqual(code.co_varnames[:1], ("n",))
        self.assertEqual(code.co_cellvars, ("total",))
        self.assertIn("add", dis.Bytecode(code).dis())
        copy = types.FunctionType(m.gen.__code__, {"range": range, "LIMIT": 2})
        self.assertEqual(list(copy(3)), [0, 2, 4])
        self.assertEqual(
            m.fails.__code__.replace(co_name="other").co_name, "other"
        )
        self.assertEqual(hash(m.gen.__code__), hash(m.gen.__code__.replace()))

    def test_reads_of_spec(self):
        for text, want in (
            ("def f(): return __spec__.name\n", True),
            ("def f(): return __loader__ is not None\n", True),
            ("def f(): return globals()['__spec__'].name\n", True),
            ("def f(): return vars().get('__spec__')\n", False),
            ("import sys\ndef f(): return sys.modules[__name__].__spec__.name\n",
             True),
            ("class C:\n    def f(self): return __spec__.name\nf = C().f\n", True),
        ):
            name, path = self.write(text)
            for _ in range(2):
                got = self.fresh(name).f()
                if want:
                    self.assertIn(got, (name, True))
                else:
                    self.assertIsNone(got)
        # In a program that hasn't loaded importlib.
        name, path = self.write(
            "import sys\nX = 'importlib.machinery' in sys.modules\n"
            "def f(m): return m.__spec__.name, __name__\n"
            "def g(): return __spec__.name\n"
        )
        env = dict(os.environ, PYTHONPATH=self.dir)
        env.pop("PYTHONDONTWRITEBYTECODE", None)
        for _ in range(2):
            out = subprocess.run(
                [sys.executable, "-c",
                 "import {0} as m; print(m.f(m), m.g())".format(name)],
                env=env, capture_output=True, text=True, check=True,
            ).stdout
            self.assertEqual(out.strip(), "(%r, %r) %s" % (name, name, name))


def walk(code):
    yield code
    for k in code.co_consts:
        if isinstance(k, types.CodeType):
            yield from walk(k)


if __name__ == "__main__":
    unittest.main()
