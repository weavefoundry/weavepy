"""functools.wraps and update_wrapper over two functions: what each
attribute is afterward, in a loop long enough to compile."""

import functools
import types
import unittest
from functools import update_wrapper, wraps


def plain(a, b=1):
    "plain's doc"
    return a, b


def bare(a):
    return a


def noted(a: int, *, k: str = "x") -> float:
    return a


def generic[T](a: T) -> T:
    return a


class Box:
    def method(self):
        "a method"
        return self


def deco(f):
    @wraps(f)
    def wrapper(*args, **kwargs):
        "the wrapper's own"
        return f(*args, **kwargs)
    return wrapper


def by_module(f):
    @functools.wraps(f)
    def wrapper(*args, **kwargs):
        return f(*args, **kwargs)
    return wrapper


def called(f):
    def wrapper(*args, **kwargs):
        return f(*args, **kwargs)
    return wraps(f)(wrapper)


def updated(f):
    def wrapper(*args, **kwargs):
        return f(*args, **kwargs)
    return update_wrapper(wrapper, f)


DECORATORS = deco, by_module, called, updated


class WrapsTest(unittest.TestCase):
    def check(self, w, f):
        for name in ("__module__", "__name__", "__qualname__", "__doc__",
                     "__annotate__"):
            self.assertIs(getattr(w, name), getattr(f, name), name)
        self.assertEqual(w.__type_params__, f.__type_params__)
        self.assertEqual(w.__annotations__, f.__annotations__)
        self.assertIs(w.__wrapped__, f)
        self.assertIsNot(w.__code__, f.__code__)
        self.assertEqual(w.__code__.co_name, "wrapper")
        self.assertIsNone(w.__defaults__)

    def test_functions(self):
        for f in (plain, bare, noted, generic, Box.method):
            for d in DECORATORS:
                for _ in range(300):
                    w = d(f)
                self.check(w, f)
                self.assertEqual(list(w.__dict__), ["__wrapped__"])
                self.assertEqual(f.__dict__, {})

    def test_calls(self):
        for d in DECORATORS:
            for i in range(300):
                self.assertEqual(d(plain)(i, b=2), (i, 2))

    def test_attributes(self):
        def f():
            pass
        f.x = [1]
        f.y = 2
        for d in DECORATORS:
            w = d(f)
            self.assertEqual(w.__dict__,
                             {"x": [1], "y": 2, "__wrapped__": f})
            self.assertIs(w.x, f.x)
            self.assertIsNot(w.__dict__, f.__dict__)
            w.z = 3
            self.assertFalse(hasattr(f, "z"))

    def test_twice(self):
        for d in DECORATORS:
            one = d(plain)
            one.tag = "one"
            two = d(one)
            self.assertIs(two.__wrapped__, one)
            self.assertEqual(two.tag, "one")
            self.assertEqual(list(two.__dict__), ["__wrapped__", "tag"])
            self.assertEqual(two.__name__, "plain")

    def test_wrapper_that_has_its_own(self):
        def w():
            pass
        w.x = 1
        w.y = 2

        def f():
            pass
        f.y = 3
        f.z = 4
        self.assertIs(update_wrapper(w, f), w)
        self.assertEqual(w.__dict__,
                         {"x": 1, "y": 3, "z": 4, "__wrapped__": f})
        self.assertEqual(list(w.__dict__), ["x", "y", "z", "__wrapped__"])

    def test_changed_first(self):
        def f(a: int):
            "doc"
        f.__name__ = "g"
        f.__qualname__ = "G.g"
        f.__module__ = None
        f.__doc__ = 5
        for d in DECORATORS:
            w = d(f)
            self.assertEqual(
                (w.__name__, w.__qualname__, w.__module__, w.__doc__),
                ("g", "G.g", None, 5))
        del f.__doc__
        self.assertIsNone(deco(f).__doc__)

    def test_deleted_module(self):
        def f():
            pass
        f.__module__ = "elsewhere"
        for d in DECORATORS:
            self.assertEqual(d(f).__module__, "elsewhere")

    def test_annotations(self):
        def w(a: bytes):
            pass
        self.assertEqual(w.__annotations__, {"a": bytes})
        update_wrapper(w, noted)
        self.assertEqual(w.__annotations__,
                         {"a": int, "k": str, "return": float})

        def v(a: bytes):
            pass

        def f(a: int):
            pass
        f.__annotations__ = {"b": str}
        self.assertEqual(v.__annotations__, {"a": bytes})
        self.assertIsNone(f.__annotate__)
        update_wrapper(v, f)
        self.assertIsNone(v.__annotate__)

    def test_itself(self):
        def f():
            pass
        self.assertIs(update_wrapper(f, f), f)
        self.assertIs(f.__wrapped__, f)
        del f.__wrapped__

    def test_other_lists(self):
        for _ in range(300):
            @wraps(plain, assigned=("__name__",))
            def w():
                "own"
            self.assertEqual((w.__name__, w.__doc__), ("plain", "own"))
            self.assertIs(w.__wrapped__, plain)

            @wraps(plain, updated=())
            def v():
                pass
            self.assertEqual(v.__doc__, "plain's doc")

    def test_other_wrapped(self):
        for f in (len, [].append, str, functools.partial(plain, 1),
                  Box().method, types.SimpleNamespace(a=1)):
            for d in DECORATORS:
                w = d(f)
                self.assertIs(w.__wrapped__, f)
                self.assertEqual(w.__name__,
                                 getattr(f, "__name__", "wrapper"))

    def test_bad_calls(self):
        for _ in range(100):
            with self.assertRaises(TypeError):
                wraps(plain)()
            with self.assertRaises(TypeError):
                wraps(plain)(bare, 1, 2, 3)
            with self.assertRaises(AttributeError):
                wraps(plain)(5)


if __name__ == "__main__":
    unittest.main()
