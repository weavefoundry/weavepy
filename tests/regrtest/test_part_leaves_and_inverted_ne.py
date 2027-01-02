"""Memoized __hash__ and __eq__ methods whose first run does more than their
later ones, != answered by a Python __eq__, and wrappers that spread their
arguments: lru_cache and singledispatchmethod."""
import functools
import sys
import unittest

N = 1500


class Memo:
    """A hash worked out once and kept."""

    made = 0

    def __init__(self, *args):
        self.args = args
        self._hash = None

    def _content(self):
        Memo.made += 1
        for a in self.args:
            if a == "bad":
                raise ValueError("bad content")
        return (type(self).__name__,) + self.args

    def __hash__(self):
        h = self._hash
        if h is None:
            h = self._hash = hash(self._content())
        return h

    def __eq__(self, other):
        if self is other:
            return True
        if type(self) is not type(other):
            return NotImplemented
        for a, b in zip(self.args, other.args):
            if a != b:
                return False
        return len(self.args) == len(other.args)


class Odd:
    """An __eq__ that answers whatever it was given."""

    def __init__(self, answer):
        self.answer = answer

    def __eq__(self, other):
        for _ in range(1):
            pass
        if isinstance(self.answer, Exception):
            raise self.answer
        return self.answer

    __hash__ = None


class Base:
    def __eq__(self, other):
        for _ in range(1):
            pass
        return "base"

    __hash__ = None


class Sub(Base):
    def __eq__(self, other):
        for _ in range(1):
            pass
        return []


class NoBool:
    def __bool__(self):
        raise RuntimeError("no truth")


def ne(a, b):
    return a != b


def eq(a, b):
    return a == b


def branch(a, b):
    if a != b:
        return "ne"
    return "eq"


def get(d, k):
    return d.get(k)


def every(test, n, want, f, *args):
    for _ in range(n):
        got = f(*args)
        if got is not want and (type(got) is not type(want) or got != want):
            test.fail("%r is not %r" % (got, want))


class PartLeafTests(unittest.TestCase):
    def test_hash_is_kept(self):
        k = Memo("a", 1)
        d = {k: "found"}
        Memo.made = 0
        every(self, N, "found", get, d, k)
        self.assertEqual(Memo.made, 0)

    def test_hash_worked_out_for_each(self):
        d = {Memo("a", 1): "found"}
        Memo.made = 0
        for i in range(N):
            self.assertEqual(get(d, Memo("a", 1)), "found")
            self.assertIsNone(get(d, Memo("a", i + 2)))
        self.assertEqual(Memo.made, 2 * N)

    def test_nested_keys(self):
        def tree(n):
            return Memo("n", tree(n - 1), tree(n - 1)) if n else Memo("x")

        d = {tree(4): 7}
        for _ in range(60):
            self.assertEqual(get(d, tree(4)), 7)
            self.assertIsNone(get(d, tree(3)))

    def test_hash_raises(self):
        d = {Memo("a"): 1}
        for i in range(N):
            with self.assertRaisesRegex(ValueError, "bad content"):
                get(d, Memo("bad"))
            self.assertEqual(get(d, Memo("a")), 1)

    def test_hash_recursion(self):
        deep = Memo("x")
        for _ in range(100000):
            deep = Memo(deep)
        try:
            for _ in range(3):
                with self.assertRaises(RecursionError):
                    get({}, deep)
        finally:
            # (Taken apart one by one: freed at once it would nest.)
            while deep.args[0] != "x":
                deep = deep.args[0]

    def test_not_implemented(self):
        a, b = Memo("a"), Odd(NotImplemented)
        every(self, N, False, eq, a, b)
        every(self, N, True, ne, a, b)
        every(self, N, False, eq, a, 5)
        every(self, N, True, ne, 5, a)

    def test_frames(self):
        seen = []

        class Look(Memo):
            def _content(self):
                seen.append(sys._getframe(1).f_code.co_name)
                return self.args

            __hash__ = Memo.__hash__

        for _ in range(300):
            get({}, Look("a"))
        self.assertEqual(set(seen), {"__hash__"})
        self.assertEqual(len(seen), 300)


class InvertedTests(unittest.TestCase):
    def test_bool(self):
        every(self, N, False, ne, Odd(True), 1)
        every(self, N, True, ne, Odd(False), 1)
        every(self, N, "eq", branch, Odd(True), 1)
        every(self, N, "ne", branch, Odd(False), 1)

    def test_other_values(self):
        for value in ("yes", "", 0, 3, None, [], [1], 0.5):
            every(self, N // 5, not value, ne, Odd(value), 1)
            want = "eq" if value else "ne"
            every(self, N // 5, want, branch, Odd(value), 1)

    def test_not_implemented(self):
        x = Odd(NotImplemented)
        every(self, N, True, ne, x, 1)
        every(self, N, False, ne, x, x)
        every(self, N, "ne", branch, x, Odd(NotImplemented))

    def test_raises(self):
        x = Odd(KeyError("eq"))
        for _ in range(N):
            with self.assertRaisesRegex(KeyError, "eq"):
                ne(x, 1)
            with self.assertRaisesRegex(KeyError, "eq"):
                branch(x, 1)

    def test_no_truth(self):
        x = Odd(NoBool())
        for _ in range(N):
            with self.assertRaisesRegex(RuntimeError, "no truth"):
                ne(x, 1)

    def test_subclass_first(self):
        every(self, N, False, ne, Base(), Base())
        every(self, N, True, ne, Base(), Sub())
        every(self, N, True, ne, Sub(), Base())

    def test_own_ne(self):
        class Own(Odd):
            def __ne__(self, other):
                return "own"

        every(self, N, "own", ne, Own(True), 1)

    def test_method_replaced(self):
        class C:
            def __eq__(self, other):
                for _ in range(1):
                    pass
                return True

        c = C()
        every(self, N, False, ne, c, 1)
        C.__eq__ = lambda self, other: False
        every(self, N, True, ne, c, 1)
        C.__ne__ = lambda self, other: "late"
        every(self, N, "late", ne, c, 1)


class WrapperTests(unittest.TestCase):
    def test_lru_cache_forwarded(self):
        calls = []

        @functools.lru_cache(maxsize=8)
        def work(*args, **kwargs):
            calls.append(args)
            if args and args[0] == "bad":
                raise ValueError("bad")
            return args, tuple(sorted(kwargs.items()))

        def outer(f):
            @functools.wraps(f)
            def wrapper(*args, **kwargs):
                try:
                    return f(*args, **kwargs)
                except TypeError:
                    return f.__wrapped__(*args, **kwargs)
            return wrapper

        g = outer(work)
        for i in range(N):
            self.assertEqual(g(1, 2), ((1, 2), ()))
            self.assertEqual(g(1, k=2), ((1,), (("k", 2),)))
            self.assertEqual(g(), ((), ()))
            self.assertEqual(g(1), ((1,), ()))
            self.assertEqual(g(1, k=3), ((1,), (("k", 3),)))
        self.assertEqual(len(calls), 5)
        info = work.cache_info()
        self.assertEqual((info.hits, info.misses), (5 * N - 5, 5))
        for i in range(N):
            self.assertEqual(g([i]), (([i],), ()))
        self.assertEqual(len(calls), 5 + N)
        for i in range(N):
            with self.assertRaises(ValueError):
                g("bad")
        self.assertEqual(len(calls), 5 + 2 * N)

    def test_lru_cache_with_memo_keys(self):
        @functools.lru_cache(maxsize=None)
        def size(m):
            return len(m.args)

        def outer(*args):
            return size(*args)

        k = Memo("a", "b")
        for _ in range(N):
            self.assertEqual(outer(k), 2)
            self.assertEqual(outer(Memo("a", "b")), 2)
            self.assertEqual(outer(Memo("a")), 1)
        self.assertEqual(size.cache_info().misses, 2)

    def test_singledispatchmethod(self):
        class Printer:
            def __init__(self, name):
                self.name = name

            @functools.singledispatchmethod
            def show(self, x, end=""):
                return "%s:object%s" % (self.name, end)

            @show.register
            def _(self, x: int, end=""):
                return "%s:int%s" % (self.name, end)

            @show.register(str)
            def _(self, x, end=""):
                return "%s:str%s" % (self.name, end)

            @show.register(list)
            @classmethod
            def _(cls, x):
                return cls.__name__

        def show(p, x):
            return p.show(x)

        p, q = Printer("p"), Printer("q")
        for _ in range(N):
            self.assertEqual(show(p, 1), "p:int")
            self.assertEqual(show(q, "s"), "q:str")
            self.assertEqual(show(p, 1.5), "p:object")
            self.assertEqual(show(q, True), "q:int")
            self.assertEqual(show(q, []), "Printer")
            self.assertEqual(p.show(1, end="!"), "p:int!")
            self.assertEqual(Printer.show(p, 1), "p:object")
        bound = p.show
        self.assertEqual(bound("s"), "p:str")
        with self.assertRaises(TypeError):
            p.show()
        Printer.show.register(float, lambda self, x: "float")
        self.assertEqual(show(p, 1.5), "float")


if __name__ == "__main__":
    unittest.main()
