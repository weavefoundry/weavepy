"""A `__getattr__` that runs as an activation (a loop, a call or a handler
in its body) is called straight from a warm read site: values, errors and
their `name` and `obj`, tracebacks, recursion, receivers that die with the
read, and every change that must send the read back to the full lookup.
An `AttributeError` built by Python code takes the read's name and
receiver exactly once, and its subclasses take the keyword fields."""

import copy
import pickle
import sys
import traceback
import unittest

N = 3000


def helper(d, k):
    for _ in (1,):
        pass
    return d[k]


class Loop:
    def __init__(self, **kw):
        self.d = kw

    def __getattr__(self, k):
        for d in (self.d,):
            if k in d:
                return d[k]
        raise AttributeError(k)


class Call:
    def __init__(self, **kw):
        self.d = kw

    def __getattr__(self, k):
        return helper(self.d, k)


class Try(dict):
    def __getattr__(self, k):
        try:
            return self[k]
        except KeyError:
            raise AttributeError("no " + k) from None


class Find(list):
    def __getattr__(self, k):
        for i, x in enumerate(self):
            if x == k:
                return i
        raise AttributeError(k)


def read_x(o, n=N):
    t = 0
    for _ in range(n):
        t += o.x
    return t


def read_stack(objs, n=N):
    t = 0
    for i in range(n):
        t += objs[i & 1].x
    return t


def read_caught(o, n=N):
    k = 0
    last = None
    for _ in range(n):
        try:
            o.nope
        except AttributeError as e:
            k += 1
            last = (str(e), e.name, e.obj is o)
        except KeyError as e:
            k += 2
            last = (str(e),)
    return k, last


class DirectHookCalls(unittest.TestCase):
    def test_values(self):
        lo, ca, tr, fi = Loop(x=1), Call(x=2), Try(x=3), Find(["a", "x"])
        self.assertEqual([read_x(o) for o in (lo, ca, tr, fi)], [N, 2 * N, 3 * N, N])
        self.assertEqual(read_stack([lo, Loop(x=5)]), 3 * N)
        self.assertEqual(read_stack([ca, tr]), 5 * N // 2)
        self.assertEqual(read_stack([fi, lo]), N)

    def test_errors_name_the_read(self):
        lo, ca, tr, fi = Loop(x=1), Call(x=2), Try(x=3), Find(["a", "x"])
        self.assertEqual(read_caught(lo), (N, ("nope", "nope", True)))
        self.assertEqual(read_caught(ca), (2 * N, ("'nope'",)))
        self.assertEqual(read_caught(tr), (N, ("no nope", "nope", True)))
        self.assertEqual(read_caught(fi), (N, ("nope", "nope", True)))

    def test_values_arrive_and_leave(self):
        class Own(Loop):
            pass

        lo, fi = Own(x=1), Find(["a", "x"])
        self.assertEqual(read_x(lo), N)
        lo.__dict__["x"] = 10
        self.assertEqual(read_x(lo), 10 * N)
        del lo.__dict__["x"]
        self.assertEqual(read_x(lo), N)
        Own.x = 100
        self.assertEqual(read_x(lo), 100 * N)
        del Own.x
        self.assertEqual(read_x(lo), N)
        self.assertEqual(read_x(fi), N)
        fi.x = 7
        self.assertEqual(read_x(fi), 7 * N)
        del fi.x
        self.assertEqual(read_x(fi), N)

    def test_hook_replaced_and_removed(self):
        class Own(Loop):
            def __getattr__(self, k):
                for d in (self.d,):
                    if k in d:
                        return d[k]
                raise AttributeError(k)

        lo = Own(x=1)
        old = Own.__getattr__
        self.assertEqual(read_x(lo), N)
        Own.__getattr__ = lambda self, k: 1000
        self.assertEqual(read_x(lo), 1000 * N)
        Own.__getattr__ = old
        self.assertEqual(read_x(lo), N)
        del Own.__getattr__
        self.assertEqual(read_x(lo), N)  # Loop's
        Own.__getattr__ = old
        self.assertEqual(read_x(lo), N)

        class Bare:
            def __getattr__(self, k):
                for _ in (1,):
                    pass
                return 1

        b = Bare()
        self.assertEqual(read_x(b), N)
        del Bare.__getattr__
        with self.assertRaises(AttributeError) as cm:
            read_x(b)
        self.assertEqual(str(cm.exception), "'Bare' object has no attribute 'x'")
        self.assertEqual(cm.exception.name, "x")
        self.assertIs(cm.exception.obj, b)

    def test_shapes_the_direct_call_does_not_bind(self):
        class Dflt:
            def __getattr__(self, k, extra=3):
                for _ in (1,):
                    pass
                return (k, extra)

        class Var:
            def __getattr__(self, *a):
                for _ in (1,):
                    pass
                return a[0]

        class Gen:
            def __getattr__(self, k):
                yield k

        class Frame:
            def __getattr__(self, k):
                for _ in (1,):
                    pass
                f = sys._getframe()
                return (f.f_code.co_name, f.f_back.f_code.co_name, k)

        def read_k(o, n=N):
            r = None
            for _ in range(n):
                r = o.key
            return r

        self.assertEqual(read_k(Dflt()), ("key", 3))
        self.assertEqual(read_k(Var()), "key")
        self.assertEqual(type(read_k(Gen())).__name__, "generator")
        self.assertEqual(read_k(Frame()), ("__getattr__", "read_k", "key"))

    def test_other_errors_and_tracebacks(self):
        class Boom:
            def __getattr__(self, k):
                for _ in (1,):
                    pass
                if k == "zero":
                    return 1 // 0
                if k == "deep":
                    return self.deeper
                if k == "named":
                    raise AttributeError(k, name="custom", obj=None)
                raise AttributeError(k)

        def read_boom(o, name, n=N):
            last = None
            for _ in range(n):
                try:
                    if name == "zero":
                        o.zero
                    elif name == "deep":
                        o.deep
                    elif name == "named":
                        o.named
                    else:
                        o.other
                except ZeroDivisionError as e:
                    last = ("zde", [f.name for f in traceback.extract_tb(e.__traceback__)])
                except AttributeError as e:
                    last = (
                        "ae", str(e), e.name, e.obj is o,
                        [f.name for f in traceback.extract_tb(e.__traceback__)],
                    )
            return last

        b = Boom()
        self.assertEqual(read_boom(b, "zero"), ("zde", ["read_boom", "__getattr__"]))
        self.assertEqual(
            read_boom(b, "deep"),
            ("ae", "deeper", "deeper", True, ["read_boom", "__getattr__", "__getattr__"]),
        )
        self.assertEqual(
            read_boom(b, "named"), ("ae", "named", "custom", False, ["read_boom", "__getattr__"])
        )
        self.assertEqual(
            read_boom(b, "other"), ("ae", "other", "other", True, ["read_boom", "__getattr__"])
        )

    def test_recursion(self):
        class Rec:
            def __getattr__(self, k):
                for _ in (1,):
                    pass
                return self.again

        o = Rec()
        k = 0
        for _ in range(20):
            try:
                o.x
            except RecursionError:
                k += 1
        self.assertEqual(k, 20)

    def test_receivers_that_die_with_the_read(self):
        log = []

        class Temp:
            def __init__(self, i):
                self.i = i

            def __getattr__(self, k):
                for _ in (1,):
                    pass
                return self.i

            def __del__(self):
                log.append(self.i)

        t = 0
        for i in range(N):
            t += Temp(i).x
            self.assertEqual(len(log), i + 1)
        self.assertEqual(t, N * (N - 1) // 2)

    def test_probes(self):
        def probes(o, n=N):
            k = 0
            for _ in range(n):
                if hasattr(o, "x"):
                    k += 1
                if hasattr(o, "nope"):
                    k += 10
                if getattr(o, "nope", None) is None:
                    k += 100
                k += getattr(o, "x", 0)
            return k

        self.assertEqual(probes(Loop(x=1)), 102 * N)
        self.assertEqual(probes(Try(x=3)), 104 * N)
        self.assertEqual(probes(Find(["a", "x"])), 102 * N)

    def test_generators_and_comprehensions(self):
        lo, ca, tr, fi = Loop(x=1), Call(x=2), Try(x=3), Find(["a", "x"])

        def gen(objs):
            for o in objs:
                yield o.x

        self.assertEqual(sum(gen([lo, tr, fi] * 2000)), 10000)
        self.assertEqual(sum([o.x for o in [lo, ca] * 2000]), 6000)
        self.assertEqual(sum(o.x for o in [tr, fi] * 2000), 8000)

    def test_hook_reads_through_itself(self):
        class Chain:
            def __init__(self):
                self.d = {"a": 1}

            def __getattr__(self, k):
                for _ in (1,):
                    pass
                if k == "b":
                    return self.a + 1
                if k == "c":
                    return self.b + 1
                return self.d[k]

        o = Chain()
        t = 0
        for _ in range(N):
            t += o.c
        self.assertEqual(t, 3 * N)


def fields(e):
    return (type(e).__name__, e.args, e.name, e.obj, sorted(e.__dict__), str(e), repr(e))


class Raiser:
    def __init__(self, exc):
        self.exc = exc

    def __getattr__(self, k):
        raise self.exc


def through(o, attr):
    try:
        getattr(o, attr)
    except AttributeError as e:
        return e


class Sub(AttributeError):
    pass


class PythonBuiltAttributeErrors(unittest.TestCase):
    def test_construction(self):
        self.assertEqual(
            fields(AttributeError("x")),
            ("AttributeError", ("x",), None, None, [], "x", "AttributeError('x')"),
        )
        self.assertEqual(fields(AttributeError())[1:4], ((), None, None))
        self.assertEqual(fields(AttributeError("a", 2))[1:6], (("a", 2), None, None, [], "('a', 2)"))
        self.assertEqual(fields(AttributeError("x", name="n", obj=5))[1:5], (("x",), "n", 5, []))
        self.assertEqual(fields(AttributeError("x", name="n"))[1:5], (("x",), "n", None, []))
        self.assertEqual(fields(AttributeError("x", name=None, obj=None))[2:4], (None, None))
        with self.assertRaises(TypeError) as cm:
            AttributeError("x", bogus=1)
        self.assertEqual(
            str(cm.exception), "AttributeError() got an unexpected keyword argument 'bogus'"
        )

    def test_fields_set_and_deleted(self):
        e = AttributeError("x")
        e.name = "set"
        e.obj = 7
        self.assertEqual(fields(e)[2:5], ("set", 7, []))
        del e.name
        self.assertEqual(fields(e)[2:5], (None, 7, []))
        e.extra = 1
        e.add_note("note")
        self.assertEqual(fields(e)[2:5], (None, 7, ["__notes__", "extra"]))
        self.assertEqual(e.__notes__, ["note"])

    def test_copies(self):
        for proto in (2, pickle.HIGHEST_PROTOCOL):
            r = pickle.loads(pickle.dumps(AttributeError("p", name="n", obj=3), proto))
            self.assertEqual(fields(r)[1:5], (("p",), "n", None, []))
            r = pickle.loads(pickle.dumps(AttributeError("q"), proto))
            self.assertEqual(fields(r)[1:5], (("q",), None, None, []))
        self.assertEqual(fields(copy.copy(AttributeError("c", name="n")))[1:4], (("c",), "n", None))
        self.assertEqual(fields(copy.deepcopy(AttributeError("d")))[1:4], (("d",), None, None))

    def test_subclasses_take_the_keyword_fields(self):
        self.assertEqual(fields(Sub("s"))[:5], ("Sub", ("s",), None, None, []))
        self.assertEqual(fields(Sub("s", name="n", obj=1))[:5], ("Sub", ("s",), "n", 1, []))

        class Passes(AttributeError):
            def __init__(self, msg, name):
                super().__init__(msg, name=name)

        self.assertEqual(fields(Passes("m", "nm"))[1:4], (("m",), "nm", None))

        class Imp(ImportError):
            pass

        e = Imp("i", name="mod", path="/p")
        self.assertEqual((e.args, e.name, e.path), (("i",), "mod", "/p"))

        class Nm(NameError):
            pass

        self.assertEqual(Nm("n", name="who").name, "who")
        with self.assertRaises(TypeError) as cm:
            Sub("s", bogus=1)
        self.assertEqual(
            str(cm.exception), "AttributeError() got an unexpected keyword argument 'bogus'"
        )

        class Val(ValueError):
            pass

        with self.assertRaises(TypeError) as cm:
            Val("v", name=1)
        self.assertEqual(str(cm.exception), "Val() takes no keyword arguments")

    def test_the_first_read_names_the_error(self):
        shared = AttributeError("shared")
        h1, h2 = Raiser(shared), Raiser(shared)
        self.assertIs(through(h1, "one"), shared)
        self.assertEqual((shared.name, shared.obj), ("one", h1))
        self.assertIs(through(h2, "two"), shared)
        self.assertEqual((shared.name, shared.obj), ("one", h1))

    def test_fields_already_set_are_kept(self):
        pre = AttributeError("pre", name="kept")
        through(Raiser(pre), "other")
        self.assertEqual((pre.name, pre.obj), ("kept", None))
        preo = AttributeError("preo", obj=9)
        through(Raiser(preo), "other")
        self.assertEqual((preo.name, preo.obj), (None, 9))

    def test_other_storage(self):
        sub = Sub("subbed")
        h = Raiser(sub)
        through(h, "zz")
        self.assertEqual((sub.name, sub.obj), ("zz", h))
        noted = AttributeError("noted")
        noted.add_note("n1")
        h = Raiser(noted)
        through(h, "yy")
        self.assertEqual((noted.name, noted.obj, noted.__notes__), ("yy", h, ["n1"]))
        dicty = AttributeError("dicty")
        dicty.other = 1
        h = Raiser(dicty)
        through(h, "ww")
        self.assertEqual((dicty.name, dicty.obj, dicty.other), ("ww", h, 1))

    def test_property_then_hook(self):
        class P:
            @property
            def prop(self):
                raise AttributeError("from prop")

            def __getattr__(self, k):
                raise AttributeError("hook " + k)

        p = P()
        e = through(p, "prop")
        self.assertEqual((e.args, e.name, e.obj), (("hook prop",), "prop", p))

    def test_warm_loop(self):
        o = Raiser(None)
        last = None
        for i in range(N):
            o.exc = AttributeError("m%d" % (i & 3))
            try:
                o.attr
            except AttributeError as e:
                last = (
                    e.args, e.name, e.obj is o, e.__context__, e.__cause__,
                    e.__suppress_context__, type(e.__traceback__).__name__,
                )
            self.assertFalse(hasattr(o, "attr"))
            self.assertEqual(getattr(o, "attr", 5), 5)
        self.assertEqual(last, (("m3",), "attr", True, None, None, False, "traceback"))


if __name__ == "__main__":
    unittest.main()
