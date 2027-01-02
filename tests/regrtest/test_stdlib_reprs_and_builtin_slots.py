"""Native stdlib paths of batch 57: array orderings and buffer_info, tee
loops, pickler attribute reads, builtin functions in special-method slots
(called without the instance, as CPython calls them), NewType calls, and
the native reprs and copies of defaultdict, partial and count, whose
errors propagate as the Python methods' did."""

import array
import collections
import copy
import functools
import io
import itertools
import operator
import pickle
import typing
import unittest

HOT = 2000


class ArrayOrderTest(unittest.TestCase):
    def test_orderings_match_lists(self):
        nan = float("nan")
        data = {
            "b": [[], [1], [1, 2], [1, -3], [-128, 127], [5, 5, 5]],
            "B": [[], [0], [255], [1, 2], [1, 2, 0]],
            "h": [[1, 2], [1, 3], [-1], [-32768]],
            "H": [[1], [65535], [1, 1]],
            "i": [[], [1, 2, 3], [1, 2, 4], [1, 2], [-5]],
            "I": [[0], [4294967295], [1, 2]],
            "l": [[1], [-1], [2**31 - 1]],
            "L": [[0], [2**32 - 1]],
            "q": [[2**63 - 1], [-2**63], [0, 1]],
            "Q": [[2**64 - 1], [0], [2**63]],
            "f": [[1.5], [nan], [1.5, nan], [-0.0], [0.0], [2.5, 1.0]],
            "d": [[nan], [nan, 1.0], [1.0, nan], [-0.0], [0.0], [1e308], []],
        }
        ops = [
            lambda a, b: a < b,
            lambda a, b: a <= b,
            lambda a, b: a > b,
            lambda a, b: a >= b,
            lambda a, b: a == b,
            lambda a, b: a != b,
        ]
        for _ in range(3):
            for code, rows in data.items():
                arrays = [array.array(code, r) for r in rows]
                for x in arrays:
                    for y in arrays:
                        for op in ops:
                            want = self.expected(op, list(x), list(y))
                            self.assertEqual(op(x, y), want, (code, x, y))
        a = array.array("i", range(20))
        b = array.array("i", range(20))
        for _ in range(HOT):
            self.assertFalse(a < b)
            self.assertTrue(a <= b)
            self.assertFalse(a > a)
            self.assertTrue(a >= a)
        self.assertTrue(array.array("i", [1, 2]) < array.array("b", [1, 3]))
        self.assertTrue(array.array("d", [1.0]) == array.array("i", [1]))

        class Sub(array.array):
            def __lt__(self, other):
                return "sub"

        self.assertEqual(Sub("i", [1]) < a, "sub")
        with self.assertRaises(TypeError):
            a < [1, 2]

    @staticmethod
    def expected(op, xs, ys):
        # CPython's array comparison: the first items that aren't `==`
        # decide (a NaN is unequal even to itself), else the lengths.
        for p, q in zip(xs, ys):
            if not p == q:
                return op(p, q)
        return op(len(xs), len(ys))

    def test_buffer_info(self):
        a = array.array("i", range(20))
        for _ in range(HOT):
            addr, n = a.buffer_info()
            self.assertEqual(n, 20)
        self.assertIsInstance(addr, int)
        self.assertEqual(array.array("d").buffer_info()[1], 0)
        u = array.array("w", "abc")
        self.assertEqual(u.buffer_info()[1], 3)


class TeeLoopTest(unittest.TestCase):
    def test_loops(self):
        for _ in range(HOT // 20):
            a, b = itertools.tee(range(10))
            self.assertEqual([x for x in a], list(range(10)))
            self.assertEqual([x for x in b], list(range(10)))
            c, d = itertools.tee(iter([1, "x", None, 2.5]))
            got = []
            for x, y in zip(c, d):
                got.append((x, y))
            self.assertEqual(got, [(1, 1), ("x", "x"), (None, None), (2.5, 2.5)])
            e, f = itertools.tee("abc")
            self.assertEqual(next(e), "a")
            self.assertEqual("".join(x for x in f), "abc")
            self.assertEqual(list(e), ["b", "c"])
            g = itertools.tee([1, 2, 3], 3)
            self.assertEqual([sum(x for x in t) for t in g], [6, 6, 6])

        def gen():
            yield 1
            raise ValueError("boom")

        h, i = itertools.tee(gen())
        out = []
        with self.assertRaises(ValueError):
            for x in h:
                out.append(x)
        self.assertEqual(out, [1])

        t, = itertools.tee(range(3), 1)
        copied = t.__copy__()
        self.assertEqual(list(t), [0, 1, 2])
        self.assertEqual(list(copied), [0, 1, 2])


class PicklerAttributeTest(unittest.TestCase):
    def test_pickler_unpickler(self):
        small = {"a": 1, "b": [1, 2], "c": "x"}
        for _ in range(HOT // 10):
            buf = io.BytesIO()
            pickle.Pickler(buf).dump(small)
            self.assertEqual(pickle.Unpickler(io.BytesIO(buf.getvalue())).load(), small)

        class P(pickle.Pickler):
            def persistent_id(self, obj):
                return "pid" if obj == "x" else None

        class U(pickle.Unpickler):
            def persistent_load(self, pid):
                return "loaded:" + pid

        buf = io.BytesIO()
        P(buf).dump(small)
        self.assertEqual(U(io.BytesIO(buf.getvalue())).load()["c"], "loaded:pid")
        u = pickle.Unpickler(io.BytesIO(pickle.dumps([1]) + pickle.dumps((2,))))
        self.assertEqual(u.load(), [1])
        self.assertEqual(u.load(), (2,))
        p = pickle.Pickler(io.BytesIO(), protocol=0)
        p.dump([1, 2])


class BuiltinSlotTest(unittest.TestCase):
    def test_builtin_function_slots_take_no_self(self):
        # A builtin function isn't a descriptor: a special method that is
        # one gets the protocol arguments alone.
        class D:
            __call__ = len
            __len__ = len

        class G:
            __getitem__ = len

        class H:
            f = abs
            __call__ = operator.itemgetter(1)

        for _ in range(HOT // 10):
            self.assertEqual(D()([1, 2, 3]), 3)
            self.assertEqual(G()["abcd"], 4)
            self.assertEqual(H().f(-3), 3)
            self.assertEqual(H()([5, 6]), 6)
        self.assertIs(D.__call__, len)
        self.assertIs(D().__call__, len)

        class Getter:
            __call__ = operator.itemgetter(0)

        self.assertEqual(Getter()("xy"), "x")
        self.assertEqual(operator.itemgetter(1)("xy"), "y")
        self.assertEqual(operator.attrgetter("real")(3), 3)
        self.assertEqual(functools.partial(max, 3)(5), 5)

    def test_newtype(self):
        UserId = typing.NewType("UserId", int)
        for _ in range(HOT):
            self.assertEqual(UserId(5), 5)
        self.assertIs(type(UserId(5)), int)
        self.assertEqual(UserId.__call__(7), 7)
        self.assertEqual(typing._idfunc.__module__, "_typing")
        with self.assertRaises(TypeError):
            UserId()
        with self.assertRaises(TypeError):
            UserId(1, 2)
        with self.assertRaises(TypeError):
            typing.NewType.__call__(UserId, 5)


class DefaultdictReprTest(unittest.TestCase):
    def test_repr(self):
        dd = collections.defaultdict(int, {1: 2, 3: 4})
        for _ in range(HOT // 10):
            self.assertEqual(repr(dd), "defaultdict(<class 'int'>, {1: 2, 3: 4})")
        self.assertEqual(repr(collections.defaultdict()), "defaultdict(None, {})")

        class Sub(collections.defaultdict):
            pass

        self.assertEqual(repr(Sub(list)), "Sub(<class 'list'>, {})")
        me = collections.defaultdict(None)
        me[1] = me
        self.assertEqual(repr(me), "defaultdict(None, {1: defaultdict(None, {...})})")

        class Factory:
            def __init__(self):
                self.owner = None

            def __repr__(self):
                return "F" + repr(self.owner)

            def __call__(self):
                return 0

        f = Factory()
        dd2 = collections.defaultdict(f)
        f.owner = dd2
        self.assertEqual(repr(dd2), "defaultdict(Fdefaultdict(..., {}), {})")

        class Bad:
            def __repr__(self):
                raise ValueError("bad")

            def __call__(self):
                return 0

        dd3 = collections.defaultdict(Bad())
        with self.assertRaises(ValueError):
            repr(dd3)
        dd3.default_factory = None
        self.assertEqual(repr(dd3), "defaultdict(None, {})")
        dd4 = collections.defaultdict(list)
        dd4["k"].append(Bad())
        dd4.default_factory = None
        with self.assertRaises(ValueError):
            repr(dd4)
        dd4.clear()
        self.assertEqual(repr(dd4), "defaultdict(None, {})")
        self.assertEqual(collections.defaultdict.__repr__(dd), repr(dd))

    def test_slot_repr_errors_propagate(self):
        class Bad:
            def __repr__(self):
                raise ValueError("bad")

        class D(dict):
            pass

        class L(list):
            pass

        cases = [
            lambda: repr(collections.defaultdict(None, {"k": [Bad()]})),
            lambda: dict.__repr__(D(k=[Bad()])),
            lambda: dict.__repr__(D(k=Bad())),
            lambda: dict.__repr__({"k": [Bad()]}),
            lambda: list.__repr__(L([Bad()])),
            lambda: list.__repr__([[Bad()]]),
            lambda: tuple.__repr__((Bad(),)),
            lambda: repr(D(k=[Bad()])),
        ]
        for case in cases:
            with self.assertRaises(ValueError):
                case()
        self.assertEqual(dict.__repr__(D(a=[1])), "{'a': [1]}")
        self.assertEqual(list.__repr__(L([1, "x"])), "[1, 'x']")
        me = D()
        me["me"] = me
        self.assertEqual(dict.__repr__(me), "{'me': {...}}")
        self.assertEqual(set.__repr__({1}), "{1}")

    def test_copy(self):
        dd = collections.defaultdict(list, {1: [2]})
        for _ in range(HOT // 10):
            c = dd.copy()
            self.assertEqual(c, dd)
            self.assertIsNot(c, dd)
            self.assertIs(c.default_factory, list)
            self.assertIs(c[1], dd[1])
        self.assertEqual(copy.copy(dd), dd)
        self.assertIs(type(copy.copy(dd)), collections.defaultdict)
        self.assertIsNone(collections.defaultdict().copy().default_factory)
        five = lambda: 5
        d5 = collections.defaultdict(five, a=1).copy()
        self.assertIs(d5.default_factory, five)
        self.assertEqual(d5["b"], 5)
        self.assertEqual(dict(d5), {"a": 1, "b": 5})

        class Sub(collections.defaultdict):
            def __init__(self, *args):
                super().__init__(*args)
                self.extra = len(args)

        s = Sub(int, {1: 2}).copy()
        self.assertIs(type(s), Sub)
        self.assertEqual(s.extra, 2)
        self.assertEqual(s, {1: 2})
        u = dd | {2: [3]}
        self.assertIs(type(u), collections.defaultdict)
        self.assertEqual(u, {1: [2], 2: [3]})
        with self.assertRaises(TypeError):
            collections.defaultdict.copy()


class ReprTest(unittest.TestCase):
    def test_partial_repr(self):
        p = functools.partial(max, 1, key=abs)
        want = "functools.partial(<built-in function max>, 1, key=<built-in function abs>)"
        for _ in range(HOT // 10):
            self.assertEqual(repr(p), want)
        self.assertEqual(repr(functools.partial(max)), "functools.partial(<built-in function max>)")

        class P(functools.partial):
            pass

        self.assertEqual(repr(P(max, "a")), f"{__name__}.{P.__qualname__}(<built-in function max>, 'a')")

        def f(*args, **kw):
            return args

        me = functools.partial(f)
        me.__setstate__((f, (me,), {"k": me}, None))
        self.assertEqual(repr(me), f"functools.partial({f!r}, ..., k=...)")

        class Bad:
            def __repr__(self):
                raise ValueError("bad")

        with self.assertRaises(ValueError):
            repr(functools.partial(f, Bad()))
        with self.assertRaises(ValueError):
            repr(functools.partial(f, k=Bad()))
        self.assertEqual(repr(functools.partial(f)), f"functools.partial({f!r})")

        target = functools.partial(f, 1, k=2)

        class Mutator:
            def __repr__(self):
                target.__setstate__((max, (), {}, None))
                return "M"

        target.__setstate__((f, (Mutator(), 3), {"k": 4}, None))
        self.assertEqual(repr(target), f"functools.partial({f!r}, M, 3, k=4)")
        self.assertEqual(repr(target), "functools.partial(<built-in function max>)")

    def test_count_repr(self):
        c = itertools.count(5)
        for _ in range(HOT):
            self.assertEqual(repr(c), "count(5)")
        self.assertEqual(repr(itertools.count(1.5, 2)), "count(1.5, 2)")
        self.assertEqual(repr(itertools.count(2, 1.0)), "count(2, 1.0)")
        next(c)
        self.assertEqual(repr(c), "count(6)")
        class C(itertools.count):
            pass

        class One(int):
            pass

        self.assertEqual(repr(C(3)), "C(3)")
        self.assertEqual(repr(C(3, 2)), "C(3, 2)")
        self.assertEqual(repr(itertools.count(1, True)), "count(1)")
        self.assertEqual(repr(itertools.count(0, One(1))), "count(0)")
        self.assertEqual(repr(itertools.count(2**70)), "count(1180591620717411303424)")
        self.assertEqual(repr(itertools.count(0, 2**70)), "count(0, 1180591620717411303424)")

        class BadFloat(float):
            def __repr__(self):
                raise ValueError("bad")

        with self.assertRaises(ValueError):
            repr(itertools.count(BadFloat(1.5), 1))
        cyc = itertools.cycle("ab")
        self.assertEqual(next(cyc), "a")


if __name__ == "__main__":
    unittest.main()
