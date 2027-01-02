"""Exceptions that leave a function called from a warm loop: the traceback's
entries and lines, each frame's `f_back` chain and post-mortem locals, when
the locals die (with the exception, or at the handler's end), constructors,
iterators and `next()`, handlers, `finally` and `with` blocks on the way,
context chaining, recursion, closures, methods, properties and operators,
generators and comprehensions, `traceback.clear_frames`, `sys.exc_info`,
`sys._getframe` and `with_traceback`.

The checks run at import, in the order written (several watch when objects
die), and their printed results are compared with CPython's, kept at the
end of the file: rerun with `--emit` under CPython to refresh them."""

import builtins
import unittest

_lines = []


def print(*args):
    _lines.append(" ".join(str(a) for a in args))


import gc
import sys
import traceback
import weakref

N = 3000


def tb_of(e):
    out = []
    tb = e.__traceback__
    while tb is not None:
        f = tb.tb_frame
        out.append((f.f_code.co_name, tb.tb_lineno - f.f_code.co_firstlineno, f.f_lineno - f.f_code.co_firstlineno))
        tb = tb.tb_next
    return out


def backs(e):
    tb = e.__traceback__
    while tb.tb_next is not None:
        tb = tb.tb_next
    f = tb.tb_frame
    out = []
    while f is not None and len(out) < 6:
        out.append((f.f_code.co_name, f.f_lineno - f.f_code.co_firstlineno))
        f = f.f_back
    return out


def local_names(e):
    out = []
    tb = e.__traceback__
    while tb is not None:
        out.append(sorted(k for k in tb.tb_frame.f_locals if not k.startswith("_")))
        tb = tb.tb_next
    return out


# ---- one frame, caught by the caller ----
def raiser(x):
    y = x + 1
    raise ValueError(y)


def catch_one():
    last = None
    n = 0
    for i in range(N):
        try:
            raiser(i)
        except ValueError as e:
            n += 1
            last = e
    return n, last


n, e = catch_one()
print("one", n, e.args, tb_of(e), backs(e)[:3], local_names(e))
print("one locals", e.__traceback__.tb_next.tb_frame.f_locals)


# ---- a fresh catching frame each time ----
def lookup(d, k):
    try:
        return fetch(d, k)
    except KeyError:
        return None


def fetch(d, k):
    v = d[k]
    return v


def fresh_catcher():
    d = {"a": 1}
    n = 0
    for i in range(N):
        if lookup(d, "zz") is None:
            n += 1
        if lookup(d, "a") == 1:
            n += 1
    return n


print("fresh", fresh_catcher())


def lookup_keep(d, k, keep):
    try:
        return fetch(d, k)
    except KeyError as e:
        keep.append(e)
        return None


def fresh_keep():
    keep = []
    d = {}
    for i in range(N):
        lookup_keep(d, i, keep)
        if len(keep) > 3:
            del keep[0]
    e = keep[-1]
    return e.args, tb_of(e), backs(e), local_names(e)


print("fresh keep", fresh_keep())


# ---- several frames ----
def r3(x):
    a = x
    return r2(x) + 1


def r2(x):
    b = x * 2
    return r1(x) + 1


def r1(x):
    c = [x]
    raise KeyError(x)


def deep():
    last = None
    for i in range(N):
        try:
            r3(i)
        except KeyError as e:
            last = e
    return last


e = deep()
print("deep", e.args, tb_of(e), backs(e), local_names(e))
print("deep format", [ln.strip().split(", ")[-1] for ln in traceback.format_tb(e.__traceback__)])


# ---- locals live as long as the traceback ----
log = []


class Res:
    def __init__(self, tag):
        self.tag = tag

    def __del__(self):
        log.append(self.tag)


def holder(i):
    r = Res(i)
    raise ValueError(i)


def holder_caller(i):
    q = Res(-i - 1)
    return holder(i)


def lifetime():
    out = []
    for i in range(N):
        try:
            holder_caller(i)
        except ValueError as e:
            out.append(len(log))
            kept = e
        out.append(len(log))
        kept = None
        out.append(len(log))
    return out[:9], out[-3:], len(log)


print("lifetime", lifetime())


def lifetime_dropped():
    # (Caught without a name: the frames' locals go with the exception.)
    del log[:]
    out = []
    for i in range(N):
        try:
            holder_caller(i)
        except ValueError:
            out.append(len(log))
        out.append(len(log))
    return out[:6], out[-2:], log[:4]


print("lifetime dropped", lifetime_dropped())


def weak_locals():
    class Obj:
        pass

    def f():
        o = Obj()
        refs.append(weakref.ref(o))
        raise RuntimeError

    refs = []
    alive = []
    for i in range(200):
        try:
            f()
        except RuntimeError as e:
            alive.append(refs[-1]() is not None)
        alive.append(refs[-1]() is not None)
    return alive[:4], sum(alive)


print("weak", weak_locals())


# ---- constructors ----
class Checked:
    def __init__(self, v):
        if v % 2:
            raise ValueError("odd %d" % (v % 4))
        self.v = v


def construct():
    ok = 0
    msgs = set()
    last = None
    for i in range(N):
        try:
            ok += Checked(i).v & 1 == 0
        except ValueError as e:
            msgs.add(str(e))
            last = e
    return ok, sorted(msgs), tb_of(last), local_names(last)


print("ctor", construct())


class Base:
    def __init__(self, v):
        self.check(v)

    def check(self, v):
        if v < 0:
            raise TypeError("neg")


def construct_nested():
    n = 0
    for i in range(N):
        try:
            Base(-1)
        except TypeError as e:
            n += 1
            last = e
    return n, tb_of(last)


print("ctor nested", construct_nested())


# ---- iterators ending ----
class Count:
    def __init__(self, n):
        self.i = 0
        self.n = n

    def __iter__(self):
        return self

    def __next__(self):
        if self.i >= self.n:
            raise StopIteration
        self.i += 1
        return self.i


def iterate():
    t = 0
    for i in range(N):
        for x in Count(3):
            t += x
    return t


print("iter", iterate())


def iterate_in_callee():
    def total(n):
        t = 0
        for x in Count(n):
            t += x
        return t

    t = 0
    for i in range(N):
        t += total(i % 4)
    return t


print("iter callee", iterate_in_callee())


def next_calls():
    t = 0
    for i in range(N):
        it = Count(1)
        next(it)
        try:
            next(it)
        except StopIteration as e:
            t += 1
            last = e
    return t, tb_of(last)


print("next", next_calls())


class KeepErr:
    def __init__(self):
        self.err = None

    def __iter__(self):
        return self

    def __next__(self):
        e = StopIteration("kept")
        self.err = e
        raise e


def swallowed_kept():
    def run(k):
        for x in k:
            pass
        return k.err

    last = None
    for i in range(N):
        last = run(KeepErr())
    return last.args, tb_of(last), backs(last)[:3]


print("swallowed", swallowed_kept())


# ---- handlers on the way ----
def with_finally(x, out):
    try:
        return r1(x)
    finally:
        out.append(x)


def with_reraise(x):
    try:
        return r1(x)
    except KeyError:
        raise


def with_translate(x):
    try:
        return r1(x)
    except KeyError as e:
        raise ValueError("translated") from e


def with_swallow(x):
    try:
        return r1(x)
    except KeyError:
        return -1


def handlers():
    out = []
    res = []
    for i in range(N):
        try:
            with_finally(i, out)
        except KeyError as e:
            a = e
        try:
            with_reraise(i)
        except KeyError as e:
            b = e
        try:
            with_translate(i)
        except ValueError as e:
            c = e
        res.append(with_swallow(i))
    return len(out), tb_of(a), tb_of(b), tb_of(c), type(c.__cause__).__name__, tb_of(c.__cause__), c.__context__ is c.__cause__, sum(res)


print("handlers", handlers())


class Ctx:
    def __init__(self, swallow):
        self.swallow = swallow
        self.seen = 0

    def __enter__(self):
        return self

    def __exit__(self, t, v, tb):
        if t is not None:
            self.seen += 1
        return self.swallow


def with_blocks():
    a = Ctx(True)
    b = Ctx(False)
    n = 0
    for i in range(N):
        with a:
            r1(i)
        try:
            with b:
                r2(i)
        except KeyError as e:
            n += 1
            last = e
    return a.seen, b.seen, n, tb_of(last)


print("with", with_blocks())


# ---- context of an exception raised while another is handled ----
def in_handler():
    last = None
    for i in range(N):
        try:
            try:
                raiser(i)
            except ValueError:
                r1(i)
        except KeyError as e:
            last = e
    return type(last.__context__).__name__, last.__context__.args, tb_of(last), tb_of(last.__context__)


print("in handler", in_handler())


# ---- recursion ----
def rec(n):
    if n == 0:
        raise IndexError("bottom")
    return rec(n - 1)


def recursion():
    last = None
    for i in range(300):
        try:
            rec(i % 20)
        except IndexError as e:
            last = e
    names = [t[0] for t in tb_of(last)]
    return len(names), names[:3], len(backs(last))


print("recursion", recursion())


def too_deep():
    def f(n):
        return f(n + 1)

    n = 0
    for i in range(5):
        try:
            f(0)
        except RecursionError as e:
            n += 1
            depth = len(tb_of(e))
    return n, depth > 50


print("too deep", too_deep())


# ---- closures, defaults, keywords, methods ----
def make(k):
    def inner(x, y=2, *, z=3):
        w = k + x + y + z
        raise LookupError(w)

    return inner


class M:
    def meth(self, a):
        return self.other(a)

    def other(self, a):
        raise OverflowError(a)

    @property
    def prop(self):
        raise AttributeError("no prop")

    @staticmethod
    def st(a):
        raise ArithmeticError(a)

    @classmethod
    def cm(cls, a):
        raise BufferError(a)


def shapes():
    inner = make(10)
    m = M()
    out = []
    for i in range(N):
        try:
            inner(1)
        except LookupError as e:
            a = e
        try:
            inner(1, z=5)
        except LookupError as e:
            b = e
        try:
            m.meth(i)
        except OverflowError as e:
            c = e
        try:
            m.prop
        except AttributeError as e:
            d = e
        try:
            M.st(i)
        except ArithmeticError as e:
            f = e
        try:
            m.cm(i)
        except BufferError as e:
            g = e
        try:
            hasattr(m, "prop")
            getattr(m, "prop", None)
        except Exception as e:
            out.append(e)
    return (a.args, tb_of(a), local_names(a)[1:], b.args, tb_of(c), local_names(c)[1:], tb_of(d), d.name, tb_of(f), tb_of(g), out)


print("shapes", shapes())


# ---- operators ----
class V:
    def __init__(self, v):
        self.v = v

    def __add__(self, o):
        raise ZeroDivisionError("add")

    def __eq__(self, o):
        raise FloatingPointError("eq")

    def __len__(self):
        raise MemoryError("len")

    def __getitem__(self, k):
        raise KeyError(k)

    def __bool__(self):
        raise AssertionError("bool")

    def __hash__(self):
        raise NotImplementedError("hash")

    def __str__(self):
        raise UnicodeError("str")

    def __contains__(self, k):
        raise EOFError("in")

    def __iter__(self):
        raise ConnectionError("iter")

    def __call__(self):
        raise PermissionError("call")

    def __setattr__(self, k, v):
        if k != "v":
            raise TimeoutError("set")
        object.__setattr__(self, k, v)


def operators():
    v = V(1)
    seen = []
    for i in range(N):
        errs = []
        for fn in (
            lambda: v + 1,
            lambda: v == 1,
            lambda: len(v),
            lambda: v[3],
            lambda: bool(v),
            lambda: hash(v),
            lambda: str(v),
            lambda: 1 in v,
            lambda: iter(v),
            lambda: v(),
            lambda: setattr(v, "w", 1),
            lambda: 1 if v else 2,
            lambda: {v: 1},
            lambda: [x for x in v],
            lambda: f"{v}",
        ):
            try:
                fn()
            except Exception as e:
                errs.append((type(e).__name__, [t[0] for t in tb_of(e)]))
        seen = errs
    return seen


def op_inline():
    v = V(1)
    n = 0
    for i in range(N):
        try:
            v + 1
        except ZeroDivisionError:
            n += 1
        try:
            v.w = 1
        except TimeoutError:
            n += 1
        try:
            v[i]
        except KeyError:
            n += 1
        try:
            if v:
                pass
        except AssertionError:
            n += 1
    return n


print("operators", operators())
print("op inline", op_inline())


# ---- generators and comprehensions between ----
def gen_raises(n):
    yield 1
    r1(n)


def gen_callers():
    n = 0
    for i in range(N):
        try:
            for x in gen_raises(i):
                pass
        except KeyError as e:
            n += 1
            last = e
        try:
            [r1(j) for j in range(2)]
        except KeyError as e:
            n += 1
            comp = e
        try:
            list(map(r1, [1]))
        except KeyError as e:
            n += 1
            mp = e
        try:
            sorted([3, 1], key=r1)
        except KeyError as e:
            n += 1
            srt = e
    return n, tb_of(last), tb_of(comp), tb_of(mp), tb_of(srt)


print("gens", gen_callers())


# ---- the exception outlives everything ----
def outlive():
    kept = []
    for i in range(N):
        try:
            r3(i)
        except KeyError as e:
            if i % 500 == 0:
                kept.append(e)
    gc.collect()
    return [(e.args, tb_of(e), local_names(e), backs(e)) for e in kept[-2:]]


print("outlive", outlive())


def frames_cleared():
    try:
        r3(7)
    except KeyError as e:
        tb = e.__traceback__
    for _ in range(N):
        try:
            r3(7)
        except KeyError as e:
            tb = e.__traceback__
    traceback.clear_frames(tb)
    out = []
    t = tb.tb_next
    while t is not None:
        out.append(dict(t.tb_frame.f_locals))
        t = t.tb_next
    return out


print("cleared", frames_cleared())


def exc_info_calls():
    def inner():
        raise ValueError(sys.exc_info()[0] is None)

    out = None
    for i in range(N):
        try:
            inner()
        except ValueError as e:
            out = (e.args, sys.exc_info()[1] is e, sys.exc_info()[2] is e.__traceback__)
    return out, sys.exc_info()


print("exc_info", exc_info_calls())


def getframe_in_callee():
    def inner():
        f = sys._getframe()
        raise ValueError(f.f_back.f_code.co_name)

    for i in range(N):
        try:
            inner()
        except ValueError as e:
            out = (e.args, e.__traceback__.tb_next.tb_frame.f_code.co_name)
    return out


print("getframe", getframe_in_callee())


def raise_existing():
    err = ValueError("shared")

    def inner():
        raise err

    for i in range(50):
        try:
            inner()
        except ValueError as e:
            pass
    return len(tb_of(err)), tb_of(err)[:2]


print("existing", raise_existing())


def with_traceback_calls():
    def inner(tb):
        raise ValueError("wt").with_traceback(tb)

    tb = None
    try:
        raise KeyError
    except KeyError as e:
        tb = e.__traceback__
    for i in range(N):
        try:
            inner(tb)
        except ValueError as e:
            last = e
    return tb_of(last)


print("with_traceback", with_traceback_calls())


EXPECTED = r"""
one 3000 (3000,) [('catch_one', 5, 9), ('raiser', 2, 2)] [('raiser', 2), ('catch_one', 9), ('<module>', 80)] [['i', 'last', 'n'], ['x', 'y']]
one locals {'x': 2999, 'y': 3000}
fresh 6000
fresh keep ((2999,), [('lookup_keep', 2, 5), ('fetch', 1, 1)], [('fetch', 1), ('lookup_keep', 5), ('fresh_keep', 8), ('<module>', 130)], [['d', 'k', 'keep'], ['d', 'k']])
deep (2999,) [('deep', 4, 7), ('r3', 2, 2), ('r2', 2, 2), ('r1', 2, 2)] [('r1', 2), ('r2', 2), ('r3', 2), ('deep', 7), ('<module>', 160)] [['i', 'last'], ['a', 'x'], ['b', 'x'], ['c', 'x']]
deep format ['in deep\n    r3(i)\n    ~~^^^', 'in r3\n    return r2(x) + 1\n           ~~^^^', 'in r2\n    return r1(x) + 1\n           ~~^^^', 'in r1\n    raise KeyError(x)']
lifetime ([0, 0, 2, 2, 2, 4, 4, 4, 6], [5998, 5998, 6000], 6000)
lifetime dropped ([0, 2, 2, 4, 4, 6], [5998, 6000], [0, -1, 1, -2])
weak ([True, False, True, False], 200)
ctor (1500, ['odd 1', 'odd 3'], [('construct', 6, 10), ('__init__', 2, 2)], [['i', 'last', 'msgs', 'ok'], ['self', 'v']])
ctor nested (3000, [('construct_nested', 4, 8), ('__init__', 1, 1), ('check', 2, 2)])
iter 18000
iter callee 7500
next (3000, [('next_calls', 6, 10), ('__next__', 2, 2)])
swallowed (('kept',), [('__next__', 3, 3)], [('__next__', 3), ('run', 3), ('swallowed_kept', 9)])
handlers (3000, [('handlers', 5, 17), ('with_finally', 2, 4), ('r1', 2, 2)], [('handlers', 9, 17), ('with_reraise', 2, 4), ('r1', 2, 2)], [('handlers', 13, 17), ('with_translate', 4, 4)], 'KeyError', [('with_translate', 2, 4), ('r1', 2, 2)], True, -3000)
with (3000, 3000, 3000, [('with_blocks', 9, 13), ('r2', 2, 2), ('r1', 2, 2)])
in handler ('ValueError', (3000,), [('in_handler', 7, 10), ('r1', 2, 2)], [('in_handler', 5, 10), ('raiser', 2, 2)])
recursion (21, ['recursion', 'rec', 'rec'], 6)
too deep (5, True)
shapes ((16,), [('shapes', 6, 34), ('inner', 2, 2)], [['k', 'w', 'x', 'y', 'z']], (18,), [('shapes', 14, 34), ('meth', 1, 1), ('other', 1, 1)], [['a', 'self'], ['a', 'self']], [('shapes', 18, 34), ('prop', 2, 2)], None, [('shapes', 22, 34), ('st', 2, 2)], [('shapes', 26, 34), ('cm', 2, 2)], [])
operators [('ZeroDivisionError', ['operators', '<lambda>', '__add__']), ('FloatingPointError', ['operators', '<lambda>', '__eq__']), ('MemoryError', ['operators', '<lambda>', '__len__']), ('KeyError', ['operators', '<lambda>', '__getitem__']), ('AssertionError', ['operators', '<lambda>', '__bool__']), ('NotImplementedError', ['operators', '<lambda>', '__hash__']), ('UnicodeError', ['operators', '<lambda>', '__str__']), ('EOFError', ['operators', '<lambda>', '__contains__']), ('ConnectionError', ['operators', '<lambda>', '__iter__']), ('PermissionError', ['operators', '<lambda>', '__call__']), ('TimeoutError', ['operators', '<lambda>', '__setattr__']), ('AssertionError', ['operators', '<lambda>', '__bool__']), ('NotImplementedError', ['operators', '<lambda>', '__hash__']), ('ConnectionError', ['operators', '<lambda>', '__iter__']), ('UnicodeError', ['operators', '<lambda>', '__str__'])]
op inline 12000
gens (12000, [('gen_callers', 4, 24), ('gen_raises', 2, 2), ('r1', 2, 2)], [('gen_callers', 10, 24), ('r1', 2, 2)], [('gen_callers', 15, 24), ('r1', 2, 2)], [('gen_callers', 20, 24), ('r1', 2, 2)])
outlive [((2000,), [('outlive', 4, 9), ('r3', 2, 2), ('r2', 2, 2), ('r1', 2, 2)], [['e', 'i', 'kept'], ['a', 'x'], ['b', 'x'], ['c', 'x']], [('r1', 2), ('r2', 2), ('r3', 2), ('outlive', 9), ('<module>', 733)]), ((2500,), [('outlive', 4, 9), ('r3', 2, 2), ('r2', 2, 2), ('r1', 2, 2)], [['e', 'i', 'kept'], ['a', 'x'], ['b', 'x'], ['c', 'x']], [('r1', 2), ('r2', 2), ('r3', 2), ('outlive', 9), ('<module>', 733)])]
cleared [{}, {}, {}]
exc_info (((True,), True, True), (None, None, None))
getframe (('getframe_in_callee',), 'inner')
existing (100, [('raise_existing', 8, 11), ('inner', 1, 1)])
with_traceback [('with_traceback_calls', 11, 14), ('inner', 1, 1), ('with_traceback_calls', 6, 14)]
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
