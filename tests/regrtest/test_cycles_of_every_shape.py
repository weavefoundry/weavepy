"""Garbage cycles are freed, whatever they pass through.

Each case makes a cycle that holds `s`. Once it's garbage and collected,
nothing may hold `s` any longer. The reference count is what tells: weak
references are cleared whether or not the memory is freed.
"""
import collections
import contextlib
import dataclasses
import functools
import gc
import itertools
import json
import re
import sys
import types
import unittest
import weakref

CASES = {}


def case(f):
    CASES[f.__name__] = f
    return f


class P:
    def __init__(self, x):
        self.x = x

    def m(self):
        return self.x


# Functions


@case
def recursive_closure(s):
    def v(n):
        return v(n - 1) if n else s
    v(2)


@case
def mutual_closures(s):
    def a():
        return b, s

    def b():
        return a


@case
def recursive_lambda(s):
    f = lambda: (f, s)


@case
def nested_closures(s):
    def a():
        def b():
            return a, s
        return b
    a()


@case
def bound_method_in_a_closure(s):
    m = P(s).m

    def f():
        return f, m


@case
def wrapped(s):
    def d(f):
        @functools.wraps(f)
        def w(*a):
            return w, f, s
        return w

    @d
    def g():
        return g


@case
def cached(s):
    @functools.lru_cache
    def f(n):
        return f(n - 1) if n else 0
    f(3)
    f.s = s


@case
def partial_of_itself(s):
    def f(x):
        return p
    p = functools.partial(f, s)
    p()


@case
def defaults(s):
    xs = [s]

    def f(a=xs):
        pass
    xs.append(f)


@case
def keyword_defaults(s):
    def f(*, k=None):
        pass
    f.__kwdefaults__ = {"k": [f, s]}


@case
def function_attribute(s):
    def f():
        pass
    f.f = f
    f.s = s


@case
def method_of_a_closure(s):
    m = types.MethodType(lambda self: (m, s), 1)


@case
def used_as_a_key(s):
    def k(x):
        return k and s and 1
    sorted([2, 1], key=k)
    list(map(k, [1]))


@case
def replacement(s):
    def r(m):
        return r and s and "x"
    re.sub("a", r, "bab")


@case
def callable_iterator(s):
    i = iter(lambda: (i, s), None)


@case
def context_manager(s):
    @contextlib.contextmanager
    def cm():
        yield cm, s
    with cm():
        pass


@case
def weakref_callback(s):
    o = P(s)

    def cb(r):
        return cb, s
    o.w = weakref.ref(o, cb)


# Generators and iterators


@case
def generator(s):
    def g():
        yield h
        s
    h = g()
    next(h)


@case
def generator_sent_itself(s):
    def g():
        me = yield
        yield s
    h = g()
    next(h)
    h.send(h)


@case
def generator_expression(s):
    xs = []
    xs.append(x for x in xs)
    xs.append(s)


@case
def iterators(s):
    for make in (iter, reversed, enumerate, itertools.cycle,
                 itertools.permutations, itertools.pairwise,
                 itertools.chain, itertools.repeat, itertools.tee):
        xs = [s]
        xs.append(make(xs))


@case
def map_of_its_function(s):
    m = map(lambda x: (x, m), [s])


@case
def coroutine(s):
    @types.coroutine
    def wait():
        yield

    async def f():
        await wait()
        c, s
    c = f()
    c.send(None)


# Classes and instances


@case
def class_in_its_method(s):
    class K:
        v = s

        def m(self):
            return K


@case
def zero_argument_super(s):
    class K(P):
        def __init__(self):
            super().__init__(s)
            self.me = self
    K()


@case
def instance_in_a_list(s):
    # Nothing the instance holds leads anywhere, but its class does.
    class K:
        def m(self):
            return xs, s
    xs = [K()]


@case
def instance_in_a_dict(s):
    class K:
        def m(self):
            return d, s
    d = {1: K()}


@case
def instance_of_a_made_class(s):
    xs = []
    xs.append(type("K", (), {"m": lambda self: (xs, s)})())


@case
def dataclass(s):
    @dataclasses.dataclass
    class D:
        a: object
        b: object = None
    d = D(s)
    d.b = d


@case
def cached_property(s):
    class K:
        @functools.cached_property
        def p(self):
            return self, s
    K().p


@case
def slots(s):
    class K:
        __slots__ = ("a", "b")
    k = K()
    k.a, k.b = k, s


@case
def subclasses(s):
    for base in (str, int, float, list, dict, set, tuple, bytes):
        class T(base):
            pass
        t = T()
        t.t, t.s = t, s


@case
def decoder_hooks(s):
    class D(json.JSONDecoder):
        def __init__(self):
            super().__init__(object_hook=self.hook)
            self.s = s

        def hook(self, o):
            return o
    D().decode('{"a": [1, {"b": 2}]}')


@case
def decoder_hook_closure(s):
    d = json.JSONDecoder(object_pairs_hook=lambda o: (d, s))
    d.decode('{"a": 1}')


# Containers


@case
def containers(s):
    for make in (dict, collections.OrderedDict, collections.Counter,
                 collections.ChainMap, collections.UserDict):
        d = make()
        d["d"], d["s"] = d, s
    d = collections.deque()
    d.extend((d, s))
    d = collections.defaultdict(lambda: d)
    d["x"]
    d["s"] = s


@case
def nested_tuples(s):
    for depth in (1, 2, 31, 32, 33, 100):
        xs = [s]
        t = xs
        for _ in range(depth):
            t = (t, 1)
        xs.append(t)


@case
def shared_tuple(s):
    xs = [s]
    t = (xs,)
    xs.extend((t, t))


@case
def namespace(s):
    n = types.SimpleNamespace(s=s)
    n.n = n


# Exceptions, tracebacks, and frames


def fail(x=None):
    1 / 0


@case
def exception_attribute(s):
    e = ValueError(1)
    e.me, e.s = e, s


@case
def exception_attribute_after_a_raise(s):
    def f():
        try:
            fail()
        except ZeroDivisionError as e:
            return e
    e = f()
    e.s = (e, s)


@case
def kept_exception(s):
    try:
        fail()
    except ZeroDivisionError as e:
        keep = e


@case
def kept_exception_of_a_loop(s):
    for _ in range(3):
        try:
            fail()
        except ZeroDivisionError as e:
            last = e


@case
def kept_exception_of_a_raiser(s):
    def g(x):
        try:
            fail()
        except ZeroDivisionError as e:
            keep = e
        raise KeyError
    try:
        g(s)
    except KeyError:
        pass


@case
def kept_traceback(s):
    try:
        fail()
    except ZeroDivisionError as e:
        t = e.__traceback__


@case
def kept_traceback_of_a_raiser(s):
    def g(x):
        try:
            fail()
        except ZeroDivisionError as e:
            t = e.__traceback__
        raise KeyError
    try:
        g(s)
    except KeyError:
        pass


@case
def kept_exc_info(s):
    try:
        fail()
    except ZeroDivisionError:
        info = sys.exc_info()


@case
def kept_exc_info_of_a_raiser(s):
    def g(x):
        try:
            fail()
        except ZeroDivisionError:
            info = sys.exc_info()
            raise
    try:
        g(s)
    except ZeroDivisionError:
        pass


@case
def kept_exc_info_of_a_context_manager(s):
    @contextlib.contextmanager
    def cm(x):
        try:
            yield
        except ZeroDivisionError as e:
            _, _, tb = sys.exc_info()
            raise KeyError(e).with_traceback(tb) from None
    try:
        with cm(s):
            with cm(1):
                fail()
    except (KeyError, ZeroDivisionError):
        pass


@case
def kept_traceback_of_a_generator(s):
    def g(x):
        try:
            fail()
        except ZeroDivisionError as e:
            t = e.__traceback__
        yield 1
        raise KeyError
    try:
        list(g(s))
    except KeyError:
        pass


@case
def raised_by_name(s):
    def g(x):
        e = ValueError(1)
        raise e
    try:
        g(s)
    except ValueError:
        pass


@case
def raised_again(s):
    def g():
        raise last
    last = ValueError(s)
    try:
        g()
    except ValueError:
        pass


@case
def caught_in_a_generator(s):
    def g(x):
        try:
            fail()
        except ZeroDivisionError as e:
            k = e
        yield 1
    list(g(s))


@case
def caught_in_a_class_body(s):
    class K:
        try:
            fail()
        except ZeroDivisionError as e:
            k = e
        z = s


@case
def causes(s):
    try:
        try:
            raise KeyError(s)
        except KeyError as a:
            raise ValueError from a
    except ValueError as b:
        b.b = b


@case
def group(s):
    e = ExceptionGroup("x", [ValueError(s)])
    e.e = e


@case
def own_frame(s):
    f = sys._getframe()


@case
def frame_locals(s):
    d = dict(sys._getframe().f_locals)
    d["d"] = d


class CyclesOfEveryShape(unittest.TestCase):
    def check(self, f, rounds, young):
        s = object()
        counts = []
        # (The first time, a cache may remember the last one of something.)
        for _ in range(2):
            for _ in range(rounds):
                f(s)
                if young:
                    gc.collect(0)
            gc.collect()
            gc.collect()
            counts.append(sys.getrefcount(s))
        self.assertEqual(counts[0], counts[1])

    def test_by_a_full_collection(self):
        for name, f in CASES.items():
            with self.subTest(name):
                self.check(f, 12, False)

    def test_by_young_collections(self):
        for name, f in CASES.items():
            with self.subTest(name):
                self.check(f, 12, True)

    def test_held_while_a_young_collection_runs(self):
        # The closures are garbage while the object whose bound method they
        # hold isn't yet.
        def walk(raw, children):
            def visit(x):
                for child in children():
                    visit(child)
            visit(raw)

        s = object()
        before = sys.getrefcount(s)
        for _ in range(5):
            class Kids(P):
                def m(self):
                    return ()
            p = Kids(s)
            walk(1, p.m)
            gc.collect(0)
            del p
        del Kids
        gc.collect()
        gc.collect()
        self.assertEqual(sys.getrefcount(s), before)


class WhatIsStillHeld(unittest.TestCase):
    """What something outside the garbage holds stays as it was."""

    def test_shared_with_garbage(self):
        class Box:
            pass
        kept = Box()
        kept.name = "kept"
        kept.me = kept
        t = (kept, (kept, [kept]))

        def hold(x):
            def f():
                return f, x, t
            return f
        f = hold(kept)
        cell = f.__closure__[2]
        for make in (iter, reversed, enumerate, itertools.cycle,
                     itertools.product, itertools.tee, zip, slice):
            g = Box()
            g.me, g.t, g.i = g, t, make(t)
        del g, f
        gc.collect()
        self.assertEqual((kept.name, kept.me), ("kept", kept))
        self.assertIs(t[1][1][0], kept)
        self.assertIs(cell.cell_contents, kept)

    def test_cell_of_dead_functions(self):
        def make():
            value = ["v"]

            def f():
                return f, value
            return f.__closure__
        f, value = make()
        gc.collect()
        self.assertEqual(value.cell_contents, ["v"])
        self.assertEqual(f.cell_contents()[1], ["v"])

    def test_decoder_in_use(self):
        class D(json.JSONDecoder):
            def __init__(self):
                super().__init__(object_hook=self.hook)

            def hook(self, o):
                return sorted(o)
        d = D()
        scan = d.scan_once
        del d
        gc.collect()
        self.assertEqual(scan('{"b": 1, "a": 2}', 0), (["a", "b"], 16))

    def test_exception_and_its_frames(self):
        def g(x):
            try:
                fail()
            except ZeroDivisionError as e:
                t = e.__traceback__
                keep = e
            raise KeyError(x)
        try:
            g(7)
        except KeyError as e:
            tb = e.__traceback__
        gc.collect()
        frame = tb.tb_next.tb_frame
        self.assertEqual(frame.f_code.co_name, "g")
        self.assertEqual(frame.f_locals["x"], 7)
        self.assertIs(type(frame.f_locals["keep"]), ZeroDivisionError)
        self.assertIs(frame.f_locals["t"].tb_frame, frame)


class Finalized(unittest.TestCase):
    """Garbage that has finalizers is freed as soon as other garbage is."""

    def most_held(self, make, rounds):
        s = object()
        gc.collect()
        before = most = sys.getrefcount(s)
        for _ in range(rounds):
            make(s)
            most = max(most, sys.getrefcount(s))
        gc.collect()
        self.assertEqual(sys.getrefcount(s), before)
        return most - before

    def test_del_methods(self):
        class D:
            def __init__(self, s):
                self.me, self.s = [self], s

            def __del__(self):
                runs.append(1)
        runs = []
        self.assertLess(self.most_held(D, 30000), 10000)
        self.assertEqual(len(runs), 30000)

    def test_suspended_generators(self):
        def make(s):
            def g():
                try:
                    yield h
                finally:
                    runs.append(s is None)
            h = g()
            next(h)
        runs = []
        self.assertLess(self.most_held(make, 30000), 10000)
        self.assertEqual(len(runs), 30000)

    def test_exceptions_replaced_in_nested_blocks(self):
        # One young collection finds all of it, whatever frames and
        # exceptions refer to one another.
        @contextlib.contextmanager
        def replaces(s):
            try:
                yield
            except ValueError as e:
                _, _, tb = sys.exc_info()
                raise ValueError(e, s).with_traceback(tb) from None

        def nested(s):
            try:
                with replaces(s):
                    with replaces(s):
                        with replaces(s):
                            raise ValueError(s)
            except ValueError:
                pass
        s = object()
        was = gc.isenabled()
        gc.disable()
        try:
            for _ in range(3):
                gc.collect()
                before = sys.getrefcount(s)
                nested(s)
                gc.collect(0)
                self.assertEqual(sys.getrefcount(s), before)
        finally:
            if was:
                gc.enable()

    def test_revived(self):
        class D:
            def __init__(self, n):
                self.me, self.n = [self], n

            def __del__(self):
                if self.n % 1000 == 0:
                    kept.append(self)
        kept = []
        for n in range(20000):
            D(n)
        gc.collect()
        self.assertEqual(sorted(d.n for d in kept),
                         list(range(0, 20000, 1000)))
        for d in kept:
            self.assertIs(d.me[0], d)
        kept.clear()
        del d
        gc.collect()
        self.assertEqual(kept, [])


if __name__ == "__main__":
    unittest.main()
