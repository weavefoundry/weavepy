"""A lookup miss that its caller catches without looking at it.

`m[key]` of a class whose `__getitem__` is `return self.items[key]` is
read with no call. When the key is missing and the caller's own handler
is `except KeyError:` with no name bound and nothing run before the
exception is dropped (`Mapping.get`, `Mapping.__contains__`), the error
is raised with no `__getitem__` frame behind it, since nothing can see
the difference. These tests pin every handler shape that could: a bound
name, `sys.exc_info()`, a re-raise, a chained raise, a handler for
another class, and a module that rebinds the handler's name.
"""

import collections.abc as abc
import sys
import traceback
import unittest

ROUNDS = 400


class Wraps(abc.MutableMapping):
    def __init__(self, d=None):
        self._d = dict(d or {})

    def __getitem__(self, k):
        return self._d[k]

    def __setitem__(self, k, v):
        self._d[k] = v

    def __delitem__(self, k):
        del self._d[k]

    def __iter__(self):
        return iter(self._d)

    def __len__(self):
        return len(self._d)


class Items:
    def __init__(self, xs):
        self.xs = xs

    def __getitem__(self, i):
        return self.xs[i]


def frames(e):
    return [f.name for f in traceback.extract_tb(e.__traceback__)]


def unseen(m, k):
    try:
        return m[k]
    except KeyError:
        return "default"


def unseen_pass(m, k):
    r = "none"
    try:
        r = m[k]
    except KeyError:
        pass
    return r


def bound(m, k):
    try:
        return m[k]
    except KeyError as e:
        return e.args, frames(e), e.__context__


def lookup(m, k):
    try:
        return m[k]
    except LookupError:
        return "lookup"


def anything(m, k):
    try:
        return m[k]
    except Exception:
        return "exception"


def bare(m, k):
    try:
        return m[k]
    except:  # noqa: E722
        return "bare"


def another_class(m, k):
    try:
        return m[k]
    except IndexError:
        return "index"


def inspecting(m, k):
    try:
        return m[k]
    except KeyError:
        return sys.exc_info()[0].__name__, frames(sys.exc_info()[1])


def reraising(m, k):
    try:
        return m[k]
    except KeyError:
        raise


def chaining(m, k):
    try:
        return m[k]
    except KeyError:
        raise ValueError("v")


def either(m, k):
    try:
        return m[k]
    except (KeyError, IndexError):
        return "tuple"


def with_finally(m, k, log):
    try:
        return m[k]
    except KeyError:
        return "caught"
    finally:
        log.append("finally")


def nested(m, k):
    try:
        try:
            return m[k]
        except IndexError:
            return "inner"
    except KeyError:
        return "outer"


def index(s, i):
    try:
        return s[i]
    except IndexError:
        return "index"


def index_bound(s, i):
    try:
        return s[i]
    except IndexError as e:
        return str(e), frames(e)


def shadowed(m, k, KeyError=ValueError):
    try:
        return m[k]
    except KeyError:
        return "shadowed"


def raised(f):
    try:
        f()
    except Exception as e:
        return type(e).__name__, str(e), frames(e)[1:], type(e.__context__).__name__
    return None


class HandlerShapes(unittest.TestCase):
    def setUp(self):
        self.m = Wraps({"a": 1, "b": 2})

    def test_handlers_that_never_look(self):
        m = self.m
        for _ in range(ROUNDS):
            self.assertEqual((unseen(m, "a"), unseen(m, "z")), (1, "default"))
            self.assertEqual((unseen_pass(m, "b"), unseen_pass(m, "z")), (2, "none"))
            self.assertEqual(lookup(m, "z"), "lookup")
            self.assertEqual(anything(m, "z"), "exception")
            self.assertEqual(bare(m, "z"), "bare")
            self.assertEqual(either(m, "z"), "tuple")
            self.assertEqual(nested(m, "z"), "outer")
            log = []
            self.assertEqual((with_finally(m, "z", log), log), ("caught", ["finally"]))
            # Keys the dict hashes itself, and one it can't hash.
            self.assertEqual(unseen(m, 1), "default")
            self.assertEqual(unseen(m, (1, 2)), "default")
            self.assertEqual(unseen(m, 1.5), "default")
            self.assertEqual(unseen(m, None), "default")
            self.assertEqual(raised(lambda: unseen(m, [1]))[0], "TypeError")

    def test_handlers_that_look(self):
        m = self.m
        for _ in range(ROUNDS):
            self.assertEqual(bound(m, "a"), 1)
            self.assertEqual(bound(m, "z"), (("z",), ["bound", "__getitem__"], None))
            self.assertEqual(
                inspecting(m, "z"), ("KeyError", ["inspecting", "__getitem__"])
            )
            self.assertEqual(
                raised(lambda: reraising(m, "z")),
                ("KeyError", "'z'", ["<lambda>", "reraising", "__getitem__"], "NoneType"),
            )
            self.assertEqual(
                raised(lambda: chaining(m, "z")),
                ("ValueError", "v", ["<lambda>", "chaining"], "KeyError"),
            )

    def test_a_miss_nothing_here_catches(self):
        m = self.m
        for _ in range(ROUNDS):
            self.assertEqual(
                raised(lambda: another_class(m, "z")),
                ("KeyError", "'z'", ["<lambda>", "another_class", "__getitem__"], "NoneType"),
            )
            self.assertEqual(
                raised(lambda: shadowed(m, "z")),
                ("KeyError", "'z'", ["<lambda>", "shadowed", "__getitem__"], "NoneType"),
            )
            self.assertEqual(
                raised(lambda: m["z"]),
                ("KeyError", "'z'", ["<lambda>", "__getitem__"], "NoneType"),
            )

    def test_an_index_past_a_list_or_tuple(self):
        s, t = Items([1, 2, 3]), Items((1, 2))
        for _ in range(ROUNDS):
            self.assertEqual((index(s, 1), index(s, 9), index(s, -9)), (2, "index", "index"))
            self.assertEqual(index(t, 5), "index")
            self.assertEqual(
                index_bound(s, 9),
                ("list index out of range", ["index_bound", "__getitem__"]),
            )
            self.assertEqual(
                index_bound(t, 9),
                ("tuple index out of range", ["index_bound", "__getitem__"]),
            )


class MixinMethods(unittest.TestCase):
    def test_get_contains_pop_and_setdefault(self):
        for _ in range(ROUNDS):
            m = Wraps({"a": 1, "b": 2})
            self.assertEqual((m.get("a"), m.get("z"), m.get("z", 5)), (1, None, 5))
            self.assertEqual(("a" in m, "z" in m), (True, False))
            self.assertEqual(m.pop("zz", "p"), "p")
            self.assertEqual(raised(lambda: m.pop("zz"))[:2], ("KeyError", "'zz'"))
            self.assertEqual((m.setdefault("a", 9), m.setdefault("n", 3)), (1, 3))
            self.assertEqual(m.pop("n"), 3)
            self.assertEqual(sorted(m.popitem() for _ in range(2)), [("a", 1), ("b", 2)])
            self.assertEqual(raised(m.popitem)[0], "KeyError")
            self.assertEqual(dict(m), {})


class NothingLeftBehind(unittest.TestCase):
    def test_no_exception_is_current_afterwards(self):
        m = Wraps({"a": 1})

        def after():
            try:
                m["z"]
            except KeyError:
                pass
            current = sys.exception()
            try:
                raise ValueError("next")
            except ValueError as e:
                return current, e.__context__

        for _ in range(ROUNDS):
            self.assertEqual(after(), (None, None))

    def test_a_module_that_rebinds_the_handlers_name(self):
        ns = {"__name__": "rebinds"}
        exec(
            "def f(m, k):\n"
            "    try:\n"
            "        return m[k]\n"
            "    except KeyError:\n"
            "        return 'caught'\n",
            ns,
        )
        f, m = ns["f"], Wraps({"a": 1})
        for _ in range(ROUNDS):
            self.assertEqual((f(m, "a"), f(m, "z")), (1, "caught"))
        ns["KeyError"] = IndexError
        for _ in range(ROUNDS):
            self.assertEqual(f(m, "a"), 1)
            self.assertEqual(
                raised(lambda: f(m, "z")),
                ("KeyError", "'z'", ["<lambda>", "f", "__getitem__"], "NoneType"),
            )


class PolymorphicSites(unittest.TestCase):
    """One read site over several classes, and a class changed under it."""

    def test_a_property_added_to_one_of_the_classes(self):
        class A:
            def __init__(self):
                self.x = 1
                self.n = None

        class B(A):
            def __init__(self):
                super().__init__()
                self.y = 2

        class C(A):
            def __init__(self):
                self.z = 0
                super().__init__()

        class D(A):
            pass

        def read(objs):
            return [(o.x, o.n) for o in objs]

        objs = [A(), B(), C(), D()] * 3
        for _ in range(ROUNDS):
            self.assertEqual(read(objs), [(1, None)] * 12)
        B.x = property(lambda self: "prop")
        C.n = "class attribute, shadowed"
        for _ in range(ROUNDS):
            self.assertEqual(
                read(objs), [(1, None), ("prop", None), (1, None), (1, None)] * 3
            )
        del B.x
        # (The list repeats its four objects: the first is also the fifth.)
        objs[0].x = 7
        for _ in range(ROUNDS):
            self.assertEqual(
                read(objs)[:5], [(7, None), (1, None), (1, None), (1, None), (7, None)]
            )


if __name__ == "__main__":
    unittest.main()
