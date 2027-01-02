"""Attribute reads of bound builtin methods and of functions.

`functools.wraps` of a bound builtin (what `tempfile`'s file wrapper
does for each method it hands out) reads the builtin's `__module__`,
`__name__`, `__qualname__` and `__doc__`, probes names builtins lack,
and reads the wrapper's `__dict__`. Those reads run here often enough
for compiled code to take its in-place lanes, and must answer as the
full attribute read does.
"""

import functools
import io
import unittest

ROUNDS = 2000

LACKS = ("__annotate__", "__type_params__", "__wrapped__", "__dict__", "__annotations__")


class BoundBuiltinTests(unittest.TestCase):
    def test_fields(self):
        lst = []
        buf = io.BytesIO()
        for _ in range(ROUNDS):
            m = lst.append
            self.assertIs(m.__self__, lst)
            self.assertIs(getattr(m, "__self__"), lst)
            self.assertEqual(getattr(m, "__name__"), "append")
            self.assertEqual(getattr(m, "__qualname__"), "list.append")
            self.assertIsNone(getattr(m, "__module__"))
            self.assertEqual(getattr(buf.write, "__name__"), "write")
            self.assertTrue(hasattr(m, "__name__"))
            self.assertEqual(getattr(len, "__module__"), "builtins")

    def test_doc(self):
        for _ in range(ROUNDS):
            self.assertEqual(getattr([].append, "__doc__"), list.append.__doc__)
            self.assertEqual(getattr({}.get, "__doc__"), dict.get.__doc__)
            self.assertEqual(getattr("".upper, "__doc__"), str.upper.__doc__)
            self.assertEqual(getattr((1).bit_length, "__doc__"), int.bit_length.__doc__)

    def test_missing_names(self):
        m = [].append
        for _ in range(ROUNDS):
            for name in LACKS:
                self.assertFalse(hasattr(m, name))
                self.assertFalse(hasattr(len, name))
                self.assertEqual(getattr(m, name, 5), 5)
                self.assertEqual(getattr(len, name, 6), 6)
                with self.assertRaises(AttributeError) as cm:
                    getattr(m, name)
                self.assertEqual(cm.exception.name, name)

    def test_python_method_fields(self):
        class C:
            def m(self):
                "doc of m"

        c = C()
        for _ in range(ROUNDS):
            bm = c.m
            self.assertIs(getattr(bm, "__self__"), c)
            self.assertIs(getattr(bm, "__func__"), C.m)
            self.assertEqual(getattr(bm, "__name__"), "m")
            self.assertEqual(getattr(bm, "__doc__"), "doc of m")
            self.assertEqual(getattr(bm, "__module__"), __name__)


class FunctionDictTests(unittest.TestCase):
    def test_dict_read_is_the_namespace(self):
        for _ in range(ROUNDS):
            def f():
                pass

            d = getattr(f, "__dict__")
            self.assertEqual(d, {})
            self.assertIs(d, f.__dict__)
            d["x"] = 1
            self.assertEqual(f.x, 1)
            f.y = 2
            self.assertEqual(getattr(f, "__dict__"), {"x": 1, "y": 2})

    def test_wraps_of_builtins(self):
        buf = io.BytesIO()
        for _ in range(ROUNDS):
            @functools.wraps(buf.write)
            def w(*a):
                return buf.write(*a)

            self.assertEqual(w.__name__, "write")
            self.assertEqual(w.__qualname__, "BytesIO.write")
            self.assertIsNone(w.__module__)
            self.assertEqual(w.__doc__, buf.write.__doc__)
            self.assertEqual(w.__wrapped__.__name__, "write")
            self.assertEqual(sorted(w.__dict__), ["__wrapped__"])
            self.assertEqual(w(b"ab"), 2)

    def test_wraps_of_functions(self):
        def target(a, b=1):
            "target doc"

        target.extra = 3
        for _ in range(ROUNDS):
            @functools.wraps(target)
            def w(*a, **k):
                return target(*a, **k)

            self.assertEqual(w.__name__, "target")
            self.assertEqual(w.__doc__, "target doc")
            self.assertEqual(w.extra, 3)
            self.assertIs(w.__wrapped__, target)

    def test_wraps_of_other_objects(self):
        class Callable:
            "callable doc"

            def __call__(self):
                return 1

        class Lookups:
            seen = []

            def __getattr__(self, name):
                Lookups.seen.append(name)
                if name == "__qualname__":
                    return "Q"
                raise AttributeError(name)

        class Broken:
            def __getattr__(self, name):
                if name == "__qualname__":
                    raise ValueError("no qualname")
                raise AttributeError(name)

        part = functools.partial(int, base=2)
        for _ in range(200):
            def w():
                pass

            functools.update_wrapper(w, Callable())
            self.assertEqual(w.__doc__, "callable doc")
            self.assertEqual(w.__module__, __name__)
            self.assertEqual(w.__name__, "w")

            def w2():
                pass

            functools.update_wrapper(w2, part)
            self.assertIs(w2.__wrapped__, part)
            self.assertEqual(w2.__doc__, part.__doc__)

            def w3():
                pass

            Lookups.seen.clear()
            functools.update_wrapper(w3, Lookups())
            self.assertEqual(w3.__qualname__, "Q")
            self.assertEqual(w3.__name__, "w3")
            self.assertEqual(Lookups.seen, ["__name__", "__qualname__", "__annotate__",
                                            "__type_params__"])

            def w4():
                pass

            with self.assertRaises(ValueError):
                functools.update_wrapper(w4, Broken())
            self.assertFalse(hasattr(w4, "__wrapped__"))

            def w5():
                pass

            functools.update_wrapper(w5, len)
            self.assertEqual(w5.__name__, "len")
            self.assertEqual(w5.__module__, "builtins")
            self.assertEqual(w5.__doc__, len.__doc__)

            def w6():
                pass

            functools.update_wrapper(w6, dict)
            self.assertEqual(w6.__qualname__, "dict")
            self.assertIs(w6.__wrapped__, dict)


if __name__ == "__main__":
    unittest.main()
