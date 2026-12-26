"""`hasattr(obj, name)` and `getattr(obj, name, default)` of an instance whose
class has a Python `__getattr__`, and `next(obj)` of one with a Python
`__next__`, in warm loops: the hook's answer (a false one is still found),
an `AttributeError` it raises (a fresh one, a subclass's, one kept or raised
again, one raised from a handler) read as the miss, any other error
propagating with its traceback, when the hook's locals die, hooks that call
on, classes that override `__getattribute__`, names held in variables and
`str` subclasses, the handled exception around a probe, and the error a
plain read of the same attribute gives (its name, receiver, traceback and
context). `next()` keeps the `StopIteration` its method raises, value and
traceback, and a default covers only that.

The checks run at import, in the order written (several watch when objects
die), and their printed results are compared with CPython's, kept at the
end of the file: rerun with `--emit` under CPython to refresh them."""

import builtins
import unittest

_lines = []


def print(*args):
    _lines.append(" ".join(str(a) for a in args))


import sys, gc, weakref

N = 4000
log = []

def tb_names(e):
    out = []
    tb = e.__traceback__
    while tb is not None:
        out.append(tb.tb_frame.f_code.co_name)
        tb = tb.tb_next
    return tuple(out)

class Plain:
    calls = 0
    def __init__(self):
        self.own = 5
    def __getattr__(self, name):
        Plain.calls += 1
        if name == "zz":
            raise AttributeError(name)
        if name == "false":
            return False
        if name == "none":
            return None
        if name == "key":
            raise KeyError(name)
        return 1

class Proxy:
    def __init__(self):
        self._data = {"a": 1, "f": False}
    def __getattr__(self, name):
        try:
            return self._data[name]
        except KeyError:
            raise AttributeError(name)

class ProxyNone:
    def __init__(self):
        self._data = {"a": 1}
    def __getattr__(self, name):
        try:
            return self._data[name]
        except KeyError:
            raise AttributeError(name) from None

class Catches:
    def __getattr__(self, name):
        try:
            raise KeyError(name)
        except KeyError:
            pass
        if name == "zz":
            raise AttributeError(name)
        return name == "t"

class Sub(AttributeError):
    pass

class RaisesSub:
    def __getattr__(self, name):
        raise Sub(name)

class Stored:
    def __init__(self):
        self.err = AttributeError("stored")
    def __getattr__(self, name):
        raise self.err

class Keeps:
    def __init__(self):
        self.last = None
    def __getattr__(self, name):
        e = AttributeError(name)
        self.__dict__["last"] = e
        raise e

class Noisy:
    def __init__(self, tag):
        self.tag = tag
    def __del__(self):
        log.append(("del", self.tag))

class WithLocal:
    def __getattr__(self, name):
        local = Noisy(name)
        log.append(("in", name))
        raise AttributeError(name)

class Nested:
    def __init__(self):
        self.inner = Plain()
    def __getattr__(self, name):
        if hasattr(self.inner, name):
            return getattr(self.inner, name, 7)
        raise AttributeError(name)

class Deep:
    def helper(self, name):
        raise AttributeError(name)
    def __getattr__(self, name):
        return self.helper(name)

class Override:
    def __getattribute__(self, name):
        if name == "zz":
            raise AttributeError(name)
        return 3

class Both:
    def __getattribute__(self, name):
        raise AttributeError(name)
    def __getattr__(self, name):
        if name == "zz":
            raise AttributeError(name)
        return 4

class Preset:
    def __getattr__(self, name):
        raise AttributeError(name, name="preset", obj=17)

class StrSub(str):
    pass

SENTINEL = object()

def probes(obj, names):
    seen = {}
    for i in range(N):
        for n in names:
            r = (hasattr(obj, n), getattr(obj, n, SENTINEL) is SENTINEL, getattr(obj, n, 9))
            if seen.get(n) != r:
                seen[n] = r
                log.append((type(obj).__name__, n, r, i))

probes(Plain(), ["zz", "false", "none", "other", "own"])
print("plain calls", Plain.calls)
probes(Proxy(), ["zz", "a", "f"])
probes(ProxyNone(), ["zz", "a"])
probes(Catches(), ["zz", "t", "u"])
probes(RaisesSub(), ["zz"])
probes(Nested(), ["zz", "false", "q"])
probes(Deep(), ["zz"])
probes(Override(), ["zz", "a"])
probes(Both(), ["zz", "a"])
probes(Preset(), ["zz"])
for item in log:
    print(item)
log.clear()

def stored():
    s = Stored()
    for i in range(N):
        hasattr(s, "zz")
        getattr(s, "zz", None)
    n = 0
    tb = s.err.__traceback__
    names = set()
    while tb is not None:
        n += 1
        names.add(tb.tb_frame.f_code.co_name)
        tb = tb.tb_next
    print("stored", n, sorted(names))
stored()

def keeps():
    k = Keeps()
    shapes = set()
    for i in range(N):
        hasattr(k, "zz")
        e = k.last
        shapes.add((tb_names(e), e.__context__ is None, e.args))
        getattr(k, "yy", None)
        e = k.last
        shapes.add((tb_names(e), e.__context__ is None, e.args))
    print("keeps", sorted(shapes, key=repr))
keeps()

def with_local():
    w = WithLocal()
    shapes = set()
    for i in range(N):
        del log[:]
        r = hasattr(w, "zz")
        log.append(("after", r))
        shapes.add(tuple(log))
        del log[:]
        r = getattr(w, "zz", 5)
        log.append(("after", r))
        shapes.add(tuple(log))
    del log[:]
    print("with_local", sorted(shapes, key=repr))
with_local()

def propagates():
    p = Plain()
    shapes = set()
    for i in range(N):
        try:
            hasattr(p, "key")
        except KeyError as e:
            shapes.add(("hasattr", tb_names(e), e.args))
        try:
            getattr(p, "key", None)
        except KeyError as e:
            shapes.add(("getattr", tb_names(e), e.args))
    print("propagates", sorted(shapes, key=repr))
propagates()

def in_handler():
    p = Plain()
    px = Proxy()
    shapes = set()
    for i in range(N):
        try:
            raise ValueError(i)
        except ValueError as outer:
            a = hasattr(p, "zz")
            b = getattr(px, "zz", 3)
            c = sys.exception() is outer
            shapes.add((a, b, c))
    print("in_handler", sorted(shapes, key=repr), sys.exception())
in_handler()

def reads():
    shapes = set()
    objs = [Plain(), Proxy(), ProxyNone(), Catches(), RaisesSub(), Deep(), Preset()]
    for i in range(N):
        for o in objs:
            try:
                o.zz
            except AttributeError as e:
                ctx = e.__context__
                shapes.add((type(o).__name__, tb_names(e), e.name, e.obj is o or e.obj,
                            type(ctx).__name__, e.__suppress_context__,
                            tb_names(ctx) if ctx is not None else None))
    for s in sorted(shapes, key=repr):
        print("read", s)
reads()

def read_frames():
    o = Deep()
    shapes = set()
    for i in range(N):
        try:
            o.zz
        except AttributeError as e:
            tb = e.__traceback__
            frames = []
            while tb is not None:
                f = tb.tb_frame
                frames.append((f.f_code.co_name, sorted(f.f_locals),
                               f.f_back.f_code.co_name if f.f_back is not None else None))
                tb = tb.tb_next
            shapes.add(repr(frames))
    for s in sorted(shapes):
        print("frames", s)
read_frames()

def dynamic_names():
    p = Plain()
    names = ["zz", StrSub("zz"), "own", "other", StrSub("other")]
    shapes = set()
    for i in range(N):
        for n in names:
            shapes.add((type(n).__name__, str(n), hasattr(p, n), getattr(p, n, 2)))
    try:
        hasattr(p, 3)
    except TypeError as e:
        print("bad name", e)
    try:
        getattr(p, 3, None)
    except TypeError as e:
        print("bad name", e)
    print("dynamic", sorted(shapes, key=repr))
dynamic_names()

def defaults():
    p = Plain()
    d = Noisy("default")
    ids = set()
    for i in range(N):
        ids.add(getattr(p, "zz", d) is d)
        ids.add(getattr(p, "zz", None) is None)
    del d
    gc.collect()
    print("defaults", ids, log)
    del log[:]
defaults()

class Count:
    def __init__(self, n, value=False):
        self.i = 0
        self.n = n
        self.value = value
    def __iter__(self):
        return self
    def __next__(self):
        if self.i >= self.n:
            if self.value:
                raise StopIteration(self.i)
            raise StopIteration
        self.i += 1
        return self.i

class Broken:
    def __next__(self):
        raise ValueError("broken")

class Chained:
    def __init__(self):
        self.d = {}
    def __next__(self):
        try:
            return self.d["k"]
        except KeyError:
            raise StopIteration("done")

def nexts():
    shapes = set()
    for i in range(N):
        it = Count(2)
        a = next(it), next(it)
        try:
            next(it)
        except StopIteration as e:
            shapes.add(("plain", a, e.args, tb_names(e), e.value))
        it = Count(1, True)
        next(it)
        try:
            next(it)
        except StopIteration as e:
            shapes.add(("value", e.args, tb_names(e), e.value))
        shapes.add(("default", next(it, "d"), next(Count(0), None)))
        try:
            next(Broken())
        except ValueError as e:
            shapes.add(("broken", e.args, tb_names(e)))
        shapes.add(("broken default", ) + broken_default())
        try:
            next(Chained())
        except StopIteration as e:
            shapes.add(("chained", e.args, tb_names(e), type(e.__context__).__name__))
    for s in sorted(shapes, key=repr):
        print("next", s)

def broken_default():
    try:
        next(Broken(), 1)
    except ValueError as e:
        return (e.args, tb_names(e))
    return ()
nexts()

def gen_user():
    def g(it):
        while True:
            try:
                yield next(it)
            except StopIteration:
                return
    t = 0
    for i in range(N // 4):
        for x in g(Count(3)):
            t += x
    print("gen", t)
gen_user()

def weak():
    p = Plain()
    refs = []
    class E(AttributeError):
        pass
    class H:
        def __getattr__(self, name):
            e = E(name)
            refs.append(weakref.ref(e))
            raise e
    h = H()
    alive = set()
    for i in range(200):
        hasattr(h, "zz")
        alive.add(refs[-1]() is None)
    print("weak", alive, len(refs))
weak()
class NoisyArg:
    def __getattr__(self, name):
        raise AttributeError(Noisy("arg " + name))

def noisy_arg():
    w = NoisyArg()
    shapes = set()
    for i in range(N):
        del log[:]
        r = hasattr(w, "zz")
        log.append(("after", r))
        shapes.add(tuple(log))
        del log[:]
        r = getattr(w, "zz", 5)
        log.append(("after", r))
        shapes.add(tuple(log))
    del log[:]
    print("noisy_arg", sorted(shapes, key=repr))
noisy_arg()

def has(o, n):
    return hasattr(o, n)

def get(o, n, d=None):
    return getattr(o, n, d)

class User:
    def __init__(self, o):
        self.o = o
    def has(self, n):
        return hasattr(self.o, n)
    @property
    def zz(self):
        return getattr(self.o, "zz", "prop")

def through_calls():
    p = Plain()
    x = Proxy()
    u = User(p)
    ux = User(x)
    shapes = set()
    t = 0
    for i in range(N):
        shapes.add((has(p, "zz"), has(p, "q"), get(p, "zz"), get(p, "zz", 4), get(x, "a"),
                    u.has("zz"), u.has("own"), u.zz, ux.has("zz"), ux.has("a"), ux.zz))
        t += sum(hasattr(p, n) for n in ("zz", "a", "zz", "own"))
        t += len([n for n in ("zz", "a") if getattr(x, n, None) is not None])
    print("through", sorted(shapes, key=repr), t)
through_calls()

class Rec:
    def __init__(self, depth):
        self.depth = depth
    def __getattr__(self, name):
        if len(name) < self.depth and hasattr(self, name + "x"):
            return len(name)
        if name.endswith("xxx"):
            return 0
        raise AttributeError(name)

def recursive():
    shapes = set()
    for i in range(N // 4):
        shapes.add((hasattr(Rec(5), "a"), hasattr(Rec(2), "a"), getattr(Rec(3), "a", "d"),
                    getattr(Rec(0), "xxx", "d"), hasattr(Rec(0), "y")))
    print("recursive", sorted(shapes, key=repr))
recursive()

def changing_class():
    class K:
        def __getattr__(self, name):
            raise AttributeError(name)
    k = K()
    out = []
    for i in range(N):
        if i == N // 2:
            K.zz = 11
        if i == N // 2 + 100:
            del K.zz
            k.zz = 12
        if i == N // 2 + 200:
            del k.zz
            K.__getattr__ = lambda self, name: 13
        if i == N // 2 + 300:
            del K.__getattr__
        r = (hasattr(k, "zz"), getattr(k, "zz", None))
        if not out or out[-1][1] != r:
            out.append((i, r))
    print("changing", out)
changing_class()

# The hook's constructor changes class midway, so the new `__init__` gets
# its native code inside a hook call whose activation the core loop holds:
# the hook's local still dies before the probe's caller goes on.
class NoisyB:
    def __init__(self, tag):
        self.tag = tag
    def __del__(self):
        log.append(("del", self.tag))

def switched_constructor():
    global Noisy
    first = Noisy
    w = WithLocal()
    shapes = set()
    for cls in (first, NoisyB, first):
        Noisy = cls
        for i in range(N):
            del log[:]
            r = hasattr(w, "zz")
            log.append(("after", r))
            shapes.add(tuple(log))
            del log[:]
            r = getattr(w, "zz", 5)
            log.append(("after", r))
            shapes.add(tuple(log))
    Noisy = first
    del log[:]
    print("switched", sorted(shapes, key=repr))
switched_constructor()
print("done")


EXPECTED = r"""
plain calls 48000
('Plain', 'zz', (False, True, 9), 0)
('Plain', 'false', (True, False, False), 0)
('Plain', 'none', (True, False, None), 0)
('Plain', 'other', (True, False, 1), 0)
('Plain', 'own', (True, False, 5), 0)
('Proxy', 'zz', (False, True, 9), 0)
('Proxy', 'a', (True, False, 1), 0)
('Proxy', 'f', (True, False, False), 0)
('ProxyNone', 'zz', (False, True, 9), 0)
('ProxyNone', 'a', (True, False, 1), 0)
('Catches', 'zz', (False, True, 9), 0)
('Catches', 't', (True, False, True), 0)
('Catches', 'u', (True, False, False), 0)
('RaisesSub', 'zz', (False, True, 9), 0)
('Nested', 'zz', (False, True, 9), 0)
('Nested', 'false', (True, False, False), 0)
('Nested', 'q', (True, False, 1), 0)
('Deep', 'zz', (False, True, 9), 0)
('Override', 'zz', (False, True, 9), 0)
('Override', 'a', (True, False, 3), 0)
('Both', 'zz', (False, True, 9), 0)
('Both', 'a', (True, False, 4), 0)
('Preset', 'zz', (False, True, 9), 0)
stored 8000 ['__getattr__']
keeps [(('__getattr__',), True, ('yy',)), (('__getattr__',), True, ('zz',))]
with_local [(('in', 'zz'), ('del', 'zz'), ('after', 5)), (('in', 'zz'), ('del', 'zz'), ('after', False))]
propagates [('getattr', ('propagates', '__getattr__'), ('key',)), ('hasattr', ('propagates', '__getattr__'), ('key',))]
in_handler [(False, 3, True)] None
read ('Catches', ('reads', '__getattr__'), 'zz', True, 'NoneType', False, None)
read ('Deep', ('reads', '__getattr__', 'helper'), 'zz', True, 'NoneType', False, None)
read ('Plain', ('reads', '__getattr__'), 'zz', True, 'NoneType', False, None)
read ('Preset', ('reads', '__getattr__'), 'preset', 17, 'NoneType', False, None)
read ('Proxy', ('reads', '__getattr__'), 'zz', True, 'KeyError', False, ('__getattr__',))
read ('ProxyNone', ('reads', '__getattr__'), 'zz', True, 'KeyError', True, ('__getattr__',))
read ('RaisesSub', ('reads', '__getattr__'), 'zz', True, 'NoneType', False, None)
frames [('read_frames', ['e', 'f', 'frames', 'i', 'o', 'shapes', 'tb'], '<module>'), ('__getattr__', ['name', 'self'], 'read_frames'), ('helper', ['name', 'self'], '__getattr__')]
bad name attribute name must be string, not 'int'
bad name attribute name must be string, not 'int'
dynamic [('StrSub', 'other', True, 1), ('StrSub', 'zz', False, 2), ('str', 'other', True, 1), ('str', 'own', True, 5), ('str', 'zz', False, 2)]
defaults {True} [('del', 'default')]
next ('broken default', ('broken',), ('broken_default', '__next__'))
next ('broken', ('broken',), ('nexts', '__next__'))
next ('chained', ('done',), ('nexts', '__next__'), 'KeyError')
next ('default', 'd', None)
next ('plain', (1, 2), (), ('nexts', '__next__'), None)
next ('value', (1,), ('nexts', '__next__'), 1)
gen 6000
weak {False} 200
noisy_arg [(('del', 'arg zz'), ('after', 5)), (('del', 'arg zz'), ('after', False))]
through [(False, True, None, 4, 1, False, True, 'prop', False, True, 'prop')] 12000
recursive [(True, False, 'd', 0, False)]
changing [(0, (False, None)), (2000, (True, 11)), (2100, (True, 12)), (2200, (True, 13)), (2300, (False, None))]
switched [(('in', 'zz'), ('del', 'zz'), ('after', 5)), (('in', 'zz'), ('del', 'zz'), ('after', False))]
done
"""


class OutputTest(unittest.TestCase):
    maxDiff = None

    def test_output(self):
        self.assertEqual(_lines, EXPECTED.splitlines()[1:])


if __name__ == "__main__":
    import sys as _sys

    if "--emit" in _sys.argv:
        builtins.print("\n".join(_lines))
    else:
        unittest.main()
