"""Tuples, lists and dicts compared, stored to and read in hot functions
where an item's or a key's __eq__ or __hash__ is a Python method; and lookups
that raise in hot functions."""
import sys
import traceback
import unittest

N = 1200


class K:
    __slots__ = ("v",)

    def __init__(self, v):
        self.v = v

    def __hash__(self):
        if self.v == "badhash":
            raise ValueError("hash")
        return hash(str(self.v)[:1])

    def __eq__(self, other):
        for _ in range(1):
            pass
        if self.v == "boom":
            raise ZeroDivisionError("eq")
        if self.v == "ni":
            return NotImplemented
        if self.v == "str":
            return "yes"
        return type(other) is K and self.v == other.v


def eq(a, b):
    return a == b


def ne(a, b):
    return a != b


def branch(a, b):
    if a == b:
        return 1
    return 0


def put(d, k, v):
    d[k] = v
    return len(d)


def get(d, k):
    return d[k]


class Base(unittest.TestCase):
    def always(self, want, f, *args):
        for _ in range(N):
            got = f(*args)
            if got != want or type(got) is not type(want):
                self.fail("%r is not %r" % (got, want))

    def raises(self, kind, text, f, *args):
        """Raised each time, from the line of `f` it should be."""
        for _ in range(N):
            try:
                f(*args)
            except kind as e:
                self.assertEqual(str(e), text)
                names = [t.name for t in traceback.extract_tb(e.__traceback__)]
                self.assertEqual(names[:2], ["raises", f.__name__])
            else:
                self.fail("nothing raised")


class CompareTests(Base):
    def test_tuples(self):
        self.always(True, eq, (K(1), K(2)), (K(1), K(2)))
        self.always(False, eq, (K(1), K(2)), (K(1), K(3)))
        self.always(False, eq, (K(1),), (K(1), K(3)))
        self.always(1, branch, (K("str"),), (K(5),))
        self.always(0, branch, (K("ni"),), (K(5),))

    def test_lists(self):
        self.always(False, ne, [K(1)], [K(1)])
        self.always(True, ne, [K(1)], [K(2)])
        self.always(True, eq, [[K(1)], (K(2),)], [[K(1)], (K(2),)])

    def test_dicts(self):
        self.always(True, eq, {1: K(1)}, {1: K(1)})
        self.always(True, ne, {1: K(1)}, {1: K(2)})
        self.always(1, branch, {K(1): 2}, {K(1): 2})
        self.always(0, branch, {K(1): 2}, {K(1): 3})

    def test_raises(self):
        self.raises(ZeroDivisionError, "eq", eq, (K("boom"),), (K(5),))
        self.raises(ZeroDivisionError, "eq", ne, [K("boom")], [K(5)])

    def test_recursion(self):
        a = []
        a.append(a)
        b = []
        b.append(b)
        for _ in range(20):
            with self.assertRaises(RecursionError):
                eq(a, b)

    def test_list_changed_meanwhile(self):
        class Clear:
            def __eq__(self, other):
                xs.clear()
                return True

        for _ in range(N):
            xs = [Clear(), 1, 2]
            self.assertFalse(eq(xs, [0, 1, 2]))

    def test_frames(self):
        seen = set()

        class Look:
            def __eq__(self, other):
                f = sys._getframe(1)
                seen.add((f.f_code.co_name, f.f_lineno - f.f_code.co_firstlineno))
                return True

        for _ in range(N):
            eq((Look(),), (Look(),))
        self.assertEqual(seen, {("eq", 1)})


class DictTests(Base):
    def test_stores(self):
        self.always(1, put, {K("ab"): 1}, K("ab"), 2)
        self.always(2, put, {K("ab"): 1}, K("ac"), 2)
        self.raises(ZeroDivisionError, "eq", put, {K("boom"): 1}, K("bim"), 2)
        self.raises(ValueError, "hash", put, {}, K("badhash"), 2)

    def test_reads(self):
        self.always(1, get, {K("ab"): 1}, K("ab"))
        self.raises(ValueError, "hash", get, {K("ab"): 1}, K("badhash"))
        d = {K("ab"): 1, K("boom"): 3}
        self.raises(ZeroDivisionError, "eq", get, d, K("bim"))

    def test_missing(self):
        d = {K("ab"): 1}
        for _ in range(N):
            k = K("ax")
            try:
                get(d, k)
            except KeyError as e:
                self.assertIs(e.args[0], k)
            else:
                self.fail("nothing raised")

    def test_displaced_value(self):
        log = []

        class D:
            def __init__(self, n):
                self.n = n

            def __del__(self):
                log.append(self.n)

        d = {K("ab"): D(0)}
        for i in range(1, N):
            put(d, K("ab"), D(i))
            self.assertEqual(log[-1:], [i - 1])
        self.assertEqual(len(log), N - 1)

    def test_grown_meanwhile(self):
        class Grow(K):
            def __hash__(self):
                d[len(d)] = None
                return 7

            __eq__ = object.__eq__

        d = {}
        for i in range(N):
            put(d, Grow(i), i)
        self.assertEqual(len(d), 2 * N)


class CollisionTests(Base):
    """Many keys of one hash, whose comparisons touch the dict."""

    def test_same_hash(self):
        calls = []

        class Same:
            def __init__(self, v):
                self.v = v

            def __hash__(self):
                return 7

            def __eq__(self, other):
                calls.append(self.v)
                return self.v == other.v

        d = {}
        for i in range(60):
            put(d, Same(i), i)
        self.assertEqual(len(calls), 60 * 59 // 2)
        for i in range(60):
            del calls[:]
            self.assertEqual(get(d, Same(i)), i)
            self.assertEqual(calls, list(range(i + 1)))

    def test_changed_by_a_comparison(self):
        for change in ("add", "drop", "drop later", "clear"):
            class Touchy:
                def __init__(self, v):
                    self.v = v

                def __hash__(self):
                    return 7

                def __eq__(self, other):
                    if self.v == armed[0]:
                        armed[0] = None
                        if change == "add":
                            for k in range(100, 140):
                                d[k] = k
                        elif change == "drop":
                            del d[self]
                        elif change == "drop later":
                            del d[keys[5]]
                        else:
                            d.clear()
                    return self.v == other.v

            for at in range(5):
                armed = [None]
                keys = [Touchy(i) for i in range(6)]
                d = {k: k.v for k in keys}
                armed[0] = at
                probe = Touchy(5)
                put(d, probe, "new")
                want = {"add": 46, "drop": 5, "drop later": 6, "clear": 1}[change]
                self.assertEqual(len(d), want)
                armed[0] = None
                self.assertEqual(d[Touchy(5)], "new")


class LookupErrorTests(Base):
    def test_not_subscriptable(self):
        for x, name in ((5, "int"), (None, "NoneType"), (K(1), "K"),
                        (1.5, "float"), ({1}, "set"), (len, "builtin_function_or_method")):
            self.raises(TypeError, "'%s' object is not subscriptable" % name, get, x, 0)

    def test_wrong_index(self):
        for x in ([1, 2], (1, 2)):
            for i in ("a", 1.0, None, K(1)):
                text = "%s indices must be integers or slices, not %s"
                want = text % (type(x).__name__, type(i).__name__)
                self.raises(TypeError, want, get, x, i)

    def test_mixed(self):
        def first(x):
            try:
                return x[0]
            except TypeError:
                return "whole"

        class Item:
            def __getitem__(self, i):
                return "item"

        for _ in range(N):
            got = [first(x) for x in ([1], 5, "s", None, (2,), Item(), {0: 3})]
            self.assertEqual(got, [1, "whole", "s", "whole", 2, "item", 3])

    def test_class_getitem(self):
        class G:
            def __class_getitem__(cls, k):
                return (cls.__name__, k)

        self.always(("G", 3), get, G, 3)
        self.raises(TypeError, "type 'K' is not subscriptable", get, K, 3)


if __name__ == "__main__":
    unittest.main()
