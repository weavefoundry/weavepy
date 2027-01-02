"""marshal.load through a stream's buffer, trees holding `...` compiled, and
functions whose annotations nobody reads until they do."""

import ast
import functools
import gc
import inspect
import io
import marshal
import os
import tempfile
import unittest
import weakref


VALUES = [
    1,
    "text",
    b"bytes" * 3000,
    (1, 2.5, None, ("x",) * 40),
    {"a": [1, 2, 3], "b": {4, 5}},
    compile("def f(a):\n    return a + 1\nx = f(1)\n", "x.py", "exec"),
    "y" * 20000,
    [True, False, Ellipsis],
]


def same(a, b):
    if hasattr(a, "co_code"):
        return a.co_code == b.co_code and a.co_names == b.co_names
    return a == b


class LoadFromFiles(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.path = os.path.join(self.dir.name, "values.bin")

    def tearDown(self):
        self.dir.cleanup()

    def write(self, *chunks):
        with open(self.path, "wb") as f:
            for c in chunks:
                f.write(c)

    def check_stream(self, **how):
        self.write(b"head" * 4, *(marshal.dumps(v) for v in VALUES), b"tail")
        with open(self.path, "rb", **how) as f:
            self.assertEqual(f.read(16), b"head" * 4)
            at = 16
            for v in VALUES:
                self.assertTrue(same(marshal.load(f), v))
                at += len(marshal.dumps(v))
                self.assertEqual(f.tell(), at)
            self.assertEqual(f.read(), b"tail")

    def test_values_one_after_another(self):
        self.check_stream()

    def test_small_buffer(self):
        self.check_stream(buffering=16)

    def test_unbuffered(self):
        self.check_stream(buffering=0)

    def test_seek_between(self):
        a, b = marshal.dumps([1, 2]), marshal.dumps("later")
        self.write(a, b)
        with open(self.path, "rb") as f:
            marshal.load(f)
            f.seek(0)
            self.assertEqual(marshal.load(f), [1, 2])
            self.assertEqual(marshal.load(f), "later")
            f.seek(len(a))
            self.assertEqual(marshal.load(f), "later")
            self.assertRaises(EOFError, marshal.load, f)

    def test_cut_short(self):
        whole = marshal.dumps(VALUES[5])
        for n in (0, 1, 5, len(whole) // 2, len(whole) - 1):
            self.write(whole[:n])
            with open(self.path, "rb") as f:
                with self.assertRaises(EOFError):
                    marshal.load(f)

    def test_bad_data_leaves_the_rest(self):
        self.write(b"?" + marshal.dumps(5))
        with open(self.path, "rb") as f:
            self.assertRaises(ValueError, marshal.load, f)
            self.assertEqual(marshal.load(f), 5)

    def test_read_and_write(self):
        with open(self.path, "w+b") as f:
            marshal.dump([1, 2], f)
            marshal.dump("b", f)
            f.seek(0)
            self.assertEqual(marshal.load(f), [1, 2])
            f.seek(0, 2)
            marshal.dump("c", f)
            f.seek(len(marshal.dumps([1, 2])))
            self.assertEqual(marshal.load(f), "b")
            self.assertEqual(marshal.load(f), "c")

    def test_pipe_does_not_wait_for_more(self):
        r, w = os.pipe()
        with open(r, "rb") as rf, open(w, "wb") as wf:
            for v in ("one", [2, 3]):
                marshal.dump(v, wf)
                wf.flush()
                self.assertEqual(marshal.load(rf), v)

    def test_bytes_io(self):
        f = io.BytesIO(marshal.dumps(1) + marshal.dumps("two"))
        self.assertEqual([marshal.load(f), marshal.load(f)], [1, "two"])

    def test_closed(self):
        self.write(marshal.dumps(1))
        f = open(self.path, "rb")
        f.close()
        self.assertRaises(ValueError, marshal.load, f)


class EllipsisInTrees(unittest.TestCase):
    SOURCE = "def f(a: tuple[int, ...] = ...) -> ...:\n    return (a, ...)\nx = f()\n"

    def test_compiled(self):
        ns = {}
        exec(compile(ast.parse(self.SOURCE), "x", "exec"), ns)
        self.assertEqual(ns["x"], (..., ...))
        self.assertEqual(ns["f"].__annotations__["return"], ...)

    def test_still_checked(self):
        tree = ast.parse(self.SOURCE)
        tree.body[1].targets = []
        with self.assertRaisesRegex(ValueError, "empty targets on Assign"):
            compile(tree, "x", "exec")
        tree = ast.parse("x = ...")
        tree.body[0].value = ...
        with self.assertRaises(TypeError):
            compile(tree, "x", "exec")


def plain(a, b=1):
    return a


class AnnotatedFunctions(unittest.TestCase):
    def make(self):
        def f(a: int, b: str = "x", *, c: "list" = 2) -> float:
            """doc"""
            return a

        return f

    def test_names(self):
        f = self.make()
        where = "AnnotatedFunctions.make.<locals>.f"
        self.assertEqual(f.__annotate__.__qualname__, where + ".__annotate__")
        self.assertEqual(f.__annotate__.__name__, "__annotate__")
        self.assertEqual(f.__annotate__.__module__, __name__)
        self.assertEqual((f.__name__, f.__qualname__), ("f", where))
        self.assertIn(where + ".__annotate__", repr(f.__annotate__))
        g = self.make()
        self.assertIn(where + ".__annotate__", repr(g.__annotate__))

    def test_annotations(self):
        want = {"a": int, "b": str, "c": "list", "return": float}
        self.assertEqual(self.make().__annotations__, want)
        self.assertEqual(self.make().__annotate__(1), want)
        self.assertEqual(str(inspect.signature(self.make())),
                         "(a: int, b: str = 'x', *, c: 'list' = 2) -> float")

    def test_same_function_each_time(self):
        f = self.make()
        self.assertIs(f.__annotate__, f.__annotate__)
        f.__annotate__ = None
        self.assertIsNone(f.__annotate__)
        self.assertEqual(f.__annotations__, {})

    def test_renamed_before_reading(self):
        f = self.make()
        f.__qualname__ = "other"
        self.assertEqual(f.__annotate__.__qualname__,
                         "AnnotatedFunctions.make.<locals>.f.__annotate__")

    def test_wraps(self):
        f = self.make()

        @functools.wraps(f)
        def g(*a):
            return f(*a)

        self.assertEqual(g.__annotations__["a"], int)
        self.assertEqual(g.__name__, "f")
        self.assertIs(g.__annotate__, f.__annotate__)

    def test_generator_names(self):
        def gen(a: int) -> int:
            yield a

        g = gen(1)
        self.assertEqual(g.__name__, "gen")
        self.assertTrue(g.__qualname__.endswith("<locals>.gen"))
        self.assertEqual(gen.__annotations__, {"a": int, "return": int})

    def test_replaced_code_keeps_annotate(self):
        f = self.make()
        f.__code__ = plain.__code__.replace(co_name="f")
        self.assertTrue(f.__annotate__.__qualname__.endswith("make.<locals>.f.__annotate__"))
        self.assertEqual(f(3), 3)

    def test_cycles_are_collected(self):
        class C:
            pass

        def make():
            c = C()

            def f(a: c = None) -> c:
                return a

            c.f = f
            return weakref.ref(c), weakref.ref(f)

        refs = [make() for _ in range(5)]
        gc.collect()
        self.assertEqual([r() for pair in refs for r in pair], [None] * 10)

    def test_kept_alive(self):
        def make():
            seen = ["kept"]

            def f(a: seen[0]) -> seen:
                return a

            return f

        f = make()
        gc.collect()
        self.assertEqual(f.__annotations__, {"a": "kept", "return": ["kept"]})


if __name__ == "__main__":
    unittest.main()
