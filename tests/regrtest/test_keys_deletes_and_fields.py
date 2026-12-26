"""Deletes by any key, weak references as keys and with slots, bool indexes,
in-place set operators, a function's own names, `yield from` over native
iterators, exception texts, plain fields, and what a class holds."""

import contextlib
import functools
import gc
import itertools
import re
import unittest
import weakref

N = 4000


class Node:
    pass


class Equal:
    """Compares by value, not identity."""

    def __init__(self, v):
        self.v = v

    def __eq__(self, other):
        return isinstance(other, Equal) and self.v == other.v

    def __hash__(self):
        return hash(self.v)


class DeleteTest(unittest.TestCase):
    def test_keys(self):
        node = Node()
        keys = [1.5, None, True, (1, "a"), (int, 3), node, int, b"k", 2 ** 70,
                frozenset((1, 2)), "s", 7]

        def run(d, k):
            d[k] = 1
            del d[k]
            return len(d)

        for _ in range(N // 8):
            d = {}
            for k in keys:
                self.assertEqual(run(d, k), 0)

    def test_missing(self):
        def run(d, k):
            try:
                del d[k]
            except KeyError as e:
                return e.args[0]
            return "gone"

        for i in range(N):
            self.assertEqual(run({(1, 2): 0}, (1, 3)), (1, 3))
            self.assertEqual(run({(1, 2): 0}, (1, 2)), "gone")

    def test_last_reference(self):
        log = []

        class Loud:
            def __del__(self):
                log.append(1)

        def run(d, k):
            d[k] = Loud()
            del d[k]

        for i in range(N):
            run({}, (i, None))
        gc.collect()
        self.assertEqual(len(log), N)

    def test_python_equality(self):
        def run(d, k):
            del d[k]
            return len(d)

        for i in range(N):
            self.assertEqual(run({Equal(i): 1, Equal(i + 1): 2}, Equal(i)), 1)


class WeakKeyTest(unittest.TestCase):
    def test_refs_as_keys(self):
        a, b = Node(), Node()
        d = {weakref.ref(a): 1}
        for _ in range(N):
            self.assertEqual(d[weakref.ref(a)], 1)
            self.assertNotIn(weakref.ref(b), d)
            d[weakref.ref(b)] = 2
            del d[weakref.ref(b)]
        self.assertEqual(len(d), 1)

    def test_refs_by_value(self):
        a, b, c = Equal(1), Equal(1), Equal(2)
        for _ in range(N):
            d = {weakref.ref(a): 1}
            self.assertEqual(d[weakref.ref(b)], 1)
            self.assertNotIn(weakref.ref(c), d)

    def test_dead_refs(self):
        for _ in range(N // 10):
            a, b = Node(), Node()
            ra, rb = weakref.ref(a, id), weakref.ref(b, id)
            d = {ra: "a", rb: "b"}
            del a, b
            gc.collect(0)
            self.assertEqual((d[ra], d[rb]), ("a", "b"))
            self.assertNotEqual(ra, rb)

    def test_never_hashed(self):
        def run(d, r):
            try:
                return r in d
            except TypeError as e:
                return str(e)

        live = Node()
        for _ in range(N // 10):
            a = Node()
            r = weakref.ref(a, id)
            del a
            gc.collect(0)
            self.assertIn("weak object has gone away",
                          run({weakref.ref(live): 1}, r))

    def test_dictionaries(self):
        d, v = weakref.WeakKeyDictionary(), weakref.WeakValueDictionary()
        nodes = [Node() for _ in range(8)]
        for i in range(N):
            n = nodes[i % 8]
            d[n] = i
            v[i % 8] = n
            self.assertEqual(d[n], i)
            self.assertIs(v[i % 8], n)
            self.assertIn(n, d)
            if i % 5 == 0:
                del d[n]
                del v[i % 8]
        del n
        nodes.clear()
        gc.collect()
        self.assertEqual((len(d), len(v)), (0, 0))

    def test_ref_subclass_members(self):
        class Keyed(weakref.ref):
            __slots__ = ("key", "extra")

            def __new__(cls, ob, cb, key):
                self = super().__new__(cls, ob, cb)
                self.key = key
                return self

            def __init__(self, ob, cb, key):
                super().__init__(ob, cb)

        called = []
        for i in range(N):
            n = Node()
            r = Keyed(n, lambda r: called.append(r.key), i)
            self.assertEqual(r.key, i)
            self.assertIs(r(), n)
            with self.assertRaises(AttributeError):
                r.extra
            r.extra = [r.key]
            self.assertEqual(r.extra, [i])
            with self.assertRaises(AttributeError):
                r.other = 1
            del n
            self.assertIsNone(r())
        gc.collect()
        self.assertEqual(called, list(range(N)))

    def test_weak_method(self):
        class Box:
            def go(self):
                return 5

        b = Box()
        for _ in range(N // 4):
            m = weakref.WeakMethod(b.go)
            self.assertEqual(m()(), 5)
            self.assertEqual(m, weakref.WeakMethod(b.go))
        del b
        gc.collect()
        self.assertIsNone(m())


class IndexTest(unittest.TestCase):
    def test_bool_indexes(self):
        def read(x, t, f):
            return x[t], x[f]

        def write(x, t):
            x[t] = "w"
            return x[1]

        for i in range(N):
            self.assertEqual(read([1, 2], True, False), (2, 1))
            self.assertEqual(read((1, 2), i == i, i != i), (2, 1))
            self.assertEqual(read("ab", True, False), ("b", "a"))
            self.assertEqual(read(b"ab", True, False), (98, 97))
            self.assertEqual(read({1: "x", 0: "y"}, True, False), ("x", "y"))
            self.assertEqual(write([1, 2], True), "w")
            with self.assertRaises(IndexError):
                read([1], True, False)

    def test_tuple_keys_with_classes(self):
        table = {(int, 1): "i", (bool, True): "b", (float, 1.0): "f"}

        def find(v):
            k = (type(v), v)
            return table[k] if k in table else None

        for _ in range(N):
            self.assertEqual([find(1), find(True), find(1.0), find("1")],
                             ["i", "b", "f", None])


class SetTest(unittest.TestCase):
    def test_in_place(self):
        def sub(a, b):
            a -= b
            return a

        def both(a, b):
            a &= b
            return a

        def one(a, b):
            a ^= b
            return a

        for _ in range(N):
            for op, want in ((sub, {1}), (both, {2, 3}), (one, {1, 4})):
                a = {1, 2, 3}
                self.assertIs(op(a, {2, 3, 4}), a)
                self.assertEqual(a, want)
                self.assertEqual(op({1, 2, 3}, frozenset((2, 3, 4))), want)
            a = {1, 2}
            self.assertEqual(sub(a, a), set())
            a = {1, 2}
            self.assertEqual(one(a, a), set())
            a = {1, 2}
            self.assertEqual(both(a, a), {1, 2})

    def test_python_keys(self):
        def sub(a, b):
            a -= b
            return a

        for i in range(N):
            self.assertEqual(sub({Equal(1), Equal(2)}, {Equal(1)}),
                             {Equal(2)})

    def test_frozen_and_wrong(self):
        def sub(a, b):
            a -= b
            return a

        for _ in range(N):
            a = frozenset((1, 2))
            self.assertEqual(sub(a, {1}), {2})
            self.assertEqual(a, {1, 2})
            with self.assertRaises(TypeError):
                sub({1}, [1])

    def test_keys_minus_sequence(self):
        def run(d, names):
            return d.keys() - names

        for _ in range(N):
            self.assertEqual(run({"a": 1, "b": 2}, ["b", "c"]), {"a"})
            self.assertEqual(run({"a": 1, 2: 2}, (2, "a")), set())
            self.assertEqual(run({"a": 1, 2: 2}, (2.0,)), {"a"})
            with self.assertRaises(TypeError):
                run({"a": 1}, [[]])
            with self.assertRaises(TypeError):
                {"a": 1}.keys().isdisjoint([[]])
            with self.assertRaises(TypeError):
                {"a": 1}.items() | [[]]


class FunctionNamesTest(unittest.TestCase):
    def test_stores(self):
        def deco(f, i):
            def inner():
                return i

            inner.__name__ = f"n{i}"
            inner.__qualname__ = "q." + inner.__name__
            inner.__doc__ = f.__doc__
            inner.__module__ = "m"
            inner.__wrapped__ = f
            return inner

        def base():
            "text"

        for i in range(N):
            f = deco(base, i)
            self.assertEqual(
                (f.__name__, f.__qualname__, f.__doc__, f.__module__),
                (f"n{i}", f"q.n{i}", "text", "m"))
            self.assertEqual(f.__dict__, {"__wrapped__": base})
            self.assertIn(f"q.n{i}", repr(f))

    def test_refused(self):
        def name(f, v):
            f.__name__ = v

        def qual(f, v):
            f.__qualname__ = v

        def f():
            pass

        for _ in range(N):
            name(f, "ok")
            with self.assertRaises(TypeError):
                name(f, 3)
            with self.assertRaises(TypeError):
                qual(f, None)
            self.assertEqual(f.__name__, "ok")


class DelegateTest(unittest.TestCase):
    def test_native_iterators(self):
        def over(it):
            r = yield from it
            yield r

        for _ in range(N // 4):
            self.assertEqual(list(over(itertools.repeat(1, 2))), [1, 1, None])
            self.assertEqual(list(over(itertools.chain("ab", "c"))),
                             ["a", "b", "c", None])
            self.assertEqual(list(over({1: 2, 3: 4})), [1, 3, None])
            self.assertEqual(list(over({1: 2}.items())), [(1, 2), None])
            self.assertEqual(list(over(b"ab")), [97, 98, None])
            self.assertEqual(sorted(over({1, 2}), key=str), [1, 2, None])
            self.assertEqual(list(over(map(str, (1, 2)))), ["1", "2", None])

    def test_send_and_errors(self):
        def over(it):
            yield from it

        def bad():
            yield from zip([1], [2])
            raise KeyError("end")

        for _ in range(N // 4):
            g = over(itertools.repeat(1))
            next(g)
            with self.assertRaises(AttributeError):
                g.send(5)
            g = over(itertools.count())
            self.assertEqual([next(g), next(g)], [0, 1])
            g.close()
            with self.assertRaises(KeyError):
                list(bad())
            d = {1: 1}
            g = over(d)
            next(g)
            d[2] = 2
            with self.assertRaises(RuntimeError):
                next(g)


class TextTest(unittest.TestCase):
    def test_exception_repr(self):
        class Own(ValueError):
            def __repr__(self):
                return "own"

        def text(e):
            return f"{e!r}"

        for _ in range(N):
            self.assertEqual(text(ValueError("a", 1)), "ValueError('a', 1)")
            self.assertEqual(text(KeyError()), "KeyError()")
            self.assertEqual(text(OSError(2, "x")),
                             "FileNotFoundError(2, 'x')")
            self.assertEqual(text(Own("a")), "own")
            self.assertEqual(text(ValueError([1])), "ValueError([1])")


class FieldTest(unittest.TestCase):
    def test_slices_and_ranges(self):
        def read(x):
            return x.start, x.stop, x.step

        for _ in range(N):
            self.assertEqual(read(slice(1, 2)), (1, 2, None))
            self.assertEqual(read(slice("a", [], 3.5)), ("a", [], 3.5))
            self.assertEqual(read(range(4)), (0, 4, 1))
            self.assertEqual(read(range(2 ** 70, 0, -1)), (2 ** 70, 0, -1))
            with self.assertRaises(AttributeError):
                slice(1).other

    def test_tracebacks(self):
        def deep(n):
            if n:
                deep(n - 1)
            else:
                raise ValueError

        def walk(tb):
            out = []
            while tb is not None:
                out.append((tb.tb_frame.f_code.co_name, tb.tb_lineno > 0,
                            tb.tb_lasti >= 0))
                tb = tb.tb_next
            return out

        for _ in range(N // 10):
            try:
                deep(3)
            except ValueError as e:
                self.assertEqual(walk(e.__traceback__)[1:],
                                 [("deep", True, True)] * 4)

    def test_long_tuples(self):
        def build(a, b):
            return (a, b, a, b, a, b, a, b, a, b, a, b,
                    a, b, a, b, a, b, a, b, a, b, a, b)

        for i in range(N):
            self.assertEqual(build(i, "x"), (i, "x") * 12)


class HeldTest(unittest.TestCase):
    def test_class_values(self):
        class Holder:
            node = Node
            make = dict
            error = KeyError
            match = re.compile("a+").match
            join = "-".join

        class Below(Holder):
            pass

        def run(h):
            return (type(h.node()), h.make(a=1), h.error("k").args,
                    h.match("aab").group(), h.join("xy"))

        want = (Node, {"a": 1}, ("k",), "aa", "x-y")
        h = Holder()
        for i in range(N):
            self.assertEqual(run(h), want)
            self.assertEqual(run(Below()), want)
        h.make = list
        with self.assertRaises(TypeError):
            run(h)
        h.make = lambda a: a
        self.assertEqual(run(h)[1], 1)
        del h.make
        Holder.join = lambda self, x: x + "!"
        self.assertEqual(run(h)[4], "xy!")
        self.assertEqual(run(Below())[4], "xy!")


class ArityTest(unittest.TestCase):
    def test_len(self):
        def two(x):
            return len(x, 1)

        p = functools.partial(len, "abc")
        for _ in range(N):
            with self.assertRaises(TypeError):
                two("abc")
            with self.assertRaises(TypeError):
                p(1)
            with self.assertRaises(TypeError):
                len()
            self.assertEqual(p(), 3)


class ContextTest(unittest.TestCase):
    def test_keywords_through_contextmanager(self):
        log = []

        @contextlib.contextmanager
        def scope(name, *, depth=0):
            log.append((name, depth))
            try:
                yield depth
            finally:
                log.append("out")

        for i in range(N):
            with scope("a", depth=i) as d:
                self.assertEqual(d, i)
            log.clear()
        with self.assertRaises(TypeError):
            scope("a", other=1)
        with self.assertRaises(ValueError):
            with scope(name="b"):
                raise ValueError
        self.assertEqual(log, [("b", 0), "out"])


if __name__ == "__main__":
    unittest.main()
