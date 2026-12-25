"""Unpacking iterators whose steps run Python code, constructors called by
native loops, and descriptors on classes with ``__getattr__``, all from hot
loops: values, order of calls, and errors."""

import unittest

N = 400


def slow(x):
    for _ in (1,):
        y = x
    return y


def boom(x):
    for _ in (1,):
        if x == 2:
            raise TypeError("mine")
    return x


def outcome(f, *args):
    try:
        return f(*args)
    except Exception as e:
        return type(e).__name__, str(e)


def two(v):
    a, b = v
    return a, b


def star(v):
    a, *b = v
    return a, b


def ends(v):
    a, *b, c, d = v
    return a, b, c, d


class P:
    def __init__(self, n, m=5):
        self.n = n
        self.m = m


class NoIter:
    pass


class NoneIter:
    __iter__ = None


class BadIter:
    def __iter__(self):
        return 5


class RaisingIter:
    def __iter__(self):
        return iter(5)


class Getitem:
    def __getitem__(self, i):
        for _ in (1,):
            if i > 1:
                raise IndexError
        return i * 10


class UnpackTest(unittest.TestCase):
    def test_values(self):
        for i in range(N):
            self.assertEqual(two(map(slow, (i, 2))), (i, 2))
            self.assertEqual(two(slow(x) for x in (i, 2)), (i, 2))
            self.assertEqual(two(zip((1, 2), map(slow, (3, 4)))), ((1, 3), (2, 4)))
            self.assertEqual(two(filter(slow, (0, 1, 2))), (1, 2))
            self.assertEqual(two(Getitem()), (0, 10))
            self.assertEqual(star(map(slow, (1, 2, 3))), (1, [2, 3]))
            self.assertEqual(star(map(slow, (1,))), (1, []))
            self.assertEqual(ends(map(slow, range(5))), (0, [1, 2], 3, 4))
            (a, b), c = map(slow, ((1, 2), 3))
            self.assertEqual((a, b, c), (1, 2, 3))
            x = [0, 0]
            x[0], x[1] = map(slow, (i, 7))
            self.assertEqual(x, [i, 7])

    def test_errors(self):
        cases = [
            (two, lambda: map(boom, (1, 2)), ("TypeError", "mine")),
            (star, lambda: map(boom, (1, 2)), ("TypeError", "mine")),
            (two, lambda: map(slow, (1,)), ("ValueError", "not enough values to unpack (expected 2, got 1)")),
            (two, lambda: map(slow, (1, 2, 3)), ("ValueError", "too many values to unpack (expected 2)")),
            (ends, lambda: map(slow, (1, 2)),
             ("ValueError", "not enough values to unpack (expected at least 3, got 2)")),
            (two, NoIter, ("TypeError", "cannot unpack non-iterable NoIter object")),
            (star, NoIter, ("TypeError", "cannot unpack non-iterable NoIter object")),
            (two, NoneIter, ("TypeError", "'NoneIter' object is not iterable")),
            (two, BadIter, ("TypeError", "iter() returned non-iterator of type 'int'")),
            (two, RaisingIter, ("TypeError", "'int' object is not iterable")),
            (star, RaisingIter, ("TypeError", "'int' object is not iterable")),
            (two, lambda: 5, ("TypeError", "cannot unpack non-iterable int object")),
            (star, lambda: None, ("TypeError", "cannot unpack non-iterable NoneType object")),
        ]
        for _ in range(N // 4):
            for f, make, want in cases:
                self.assertEqual(outcome(f, make()), want)

    def test_surplus_items_stay(self):
        for _ in range(N):
            it = map(slow, range(6))
            try:
                a, b, c = it
            except ValueError:
                pass
            self.assertEqual(next(it), 4)
            g = (slow(x) for x in range(6))
            try:
                a, b, c = g
            except ValueError:
                pass
            self.assertEqual(next(g), 4)

    def test_caught_in_the_loop(self):
        seen = 0
        for i in range(N):
            try:
                a, b = map(boom, (i % 4, 0))
            except TypeError as e:
                seen += 1
                self.assertEqual(e.__traceback__.tb_next.tb_frame.f_code.co_name, "boom")
            else:
                self.assertEqual((a, b), (i % 4, 0))
        self.assertEqual(seen, N // 4)


class ConstructorTest(unittest.TestCase):
    def test_classes_called_by_loops(self):
        class Bad:
            def __init__(self, n):
                return n

        class Raises:
            def __init__(self, n):
                for _ in (1,):
                    if n:
                        raise KeyError(n)

        for i in range(N):
            a, b = map(P, (i, 2))
            self.assertEqual((a.n, a.m, b.n, b.m), (i, 5, 2, 5))
            self.assertEqual([p.n for p in map(P, "ab")], ["a", "b"])
            self.assertEqual([(p.n, p.m) for p in map(P, "ab", "cd")], [("a", "c"), ("b", "d")])
            self.assertEqual(outcome(list, map(Bad, (None, 3))),
                             ("TypeError", "__init__() should return None, not 'int'"))
            self.assertEqual(outcome(list, map(Raises, (0, 3))), ("KeyError", "3"))
            self.assertEqual(outcome(list, map(NoIter, (0,))), ("TypeError", "NoIter() takes no arguments"))

    def test_init_replaced(self):
        class Q:
            def __init__(self, n):
                self.n = n

        def other(self, n):
            self.n = -n

        for i in range(N):
            self.assertEqual([q.n for q in map(Q, (1, 2))], [1, 2] if i < N // 2 else [-1, -2])
            if i == N // 2 - 1:
                Q.__init__ = other


class HookedTest(unittest.TestCase):
    def test_descriptors(self):
        class Lazy:
            def __init__(self, f):
                self.f = f
                self.n = f.__name__

            def __get__(self, o, t):
                if o is None:
                    return self
                v = o.__dict__[self.n] = self.f(o)
                return v

        class Data:
            def __get__(self, o, t):
                for _ in (1,):
                    if o.a < 0:
                        raise AttributeError("negative")
                    if o.a == 0:
                        raise ValueError("zero")
                return o.a, t.__name__

            def __set__(self, o, v):
                o.a = v

        class H:
            def __init__(self, a):
                self.__dict__["a"] = a

            def __getattr__(self, n):
                if n.startswith("no"):
                    raise AttributeError(n)
                return "hook:" + n

            @Lazy
            def lazy(self):
                return [self.a]

            @property
            def prop(self):
                for _ in (1,):
                    if self.a < 0:
                        raise AttributeError("negative")
                    if self.a == 0:
                        raise ValueError("zero")
                return self.a

            data = Data()

        for i in range(N):
            h = H(i + 1)
            v = h.lazy
            self.assertEqual(v, [i + 1])
            self.assertIs(h.lazy, v)
            self.assertEqual(h.data, (i + 1, "H"))
            self.assertEqual(h.prop, i + 1)
            self.assertEqual(h.__dict__, {"a": i + 1, "lazy": v})
            h = H(-1)
            self.assertEqual((h.data, h.prop, h.other), ("hook:data", "hook:prop", "hook:other"))
            h = H(0)
            for f in (lambda: h.data, lambda: h.prop):
                with self.assertRaisesRegex(ValueError, "zero"):
                    f()
            self.assertIs(hasattr(h, "nothing"), False)
            self.assertIs(hasattr(h, "a"), True)
            self.assertIsNone(getattr(h, "nothing", None))

    def test_attributes_of_a_real_dict(self):
        class Q:
            kind = "class"

            def __init__(self, **kw):
                self.__dict__.update(kw)

        for i in range(N):
            q = Q(x=i)
            for name, want in (("x", i), ("y", None), ("kind", "class")):
                self.assertEqual(getattr(q, name, None), want)
                self.assertIs(hasattr(q, name), want is not None)
            q.kind = "own"
            self.assertEqual(getattr(q, "kind", None), "own")
            del q.x
            self.assertIs(hasattr(q, "x"), False)
            with self.assertRaises(AttributeError):
                getattr(q, "x")


if __name__ == "__main__":
    unittest.main()
