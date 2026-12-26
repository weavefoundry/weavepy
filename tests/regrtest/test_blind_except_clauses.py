"""An `except` clause that can't observe the exception it catches.

A clause that names its classes by global (or is bare), doesn't bind the
exception and only moves constants and locals (`pass`, `x = default`,
`continue`, `return -1`) is run without the exception being pushed,
matched or popped, and for a missing dict key, an index out of range or a
missing attribute without the exception being built at all. Nothing may
tell: these cases cover what the clause's body, finalizers, tracebacks,
`sys.exception()`, tracing, rebinding the class's name, and raising
callees could observe.

The checks run at import, in the order written (several watch when objects
die), and their printed results are compared with CPython's, kept at the
end of the file: rerun with `--emit` under CPython to refresh them."""

import builtins
import unittest

_lines = []


def print(*args):
    _lines.append(" ".join(str(a) for a in args))


import sys, gc, weakref

N = 3000
log = []

def tb_names(e):
    out = []
    tb = e.__traceback__
    while tb is not None:
        out.append(tb.tb_frame.f_code.co_name)
        tb = tb.tb_next
    return tuple(out)

class Noisy:
    def __init__(self, tag):
        self.tag = tag
    def __del__(self):
        log.append(("del", self.tag, type(sys.exception()).__name__))

# ---- the plain shapes ------------------------------------------------------

def get_pass(d, k):
    try:
        return d[k]
    except KeyError:
        pass
    return "miss"

def get_assign(d, k, default):
    try:
        x = d[k]
    except KeyError:
        x = default
    return x

def get_const(d, k):
    try:
        x = d[k]
    except KeyError:
        x = 0
    return x

def get_return(d, k):
    try:
        return d[k]
    except KeyError:
        return None

def get_return_neg(d, k):
    try:
        return d[k]
    except KeyError:
        return -1

def get_return_local(d, k, default):
    try:
        return d[k]
    except KeyError:
        return default

def get_bare(d, k):
    try:
        return d[k]
    except:
        return "bare"

def get_exception(d, k):
    try:
        return d[k]
    except Exception:
        return "exc"

def get_lookup(d, k):
    try:
        return d[k]
    except LookupError:
        return "lookup"

def get_tuple(c, k):
    try:
        return c[k]
    except (KeyError, IndexError):
        return "either"

def get_wrong(d, k):
    try:
        return d[k]
    except ValueError:
        return "wrong"

def get_second(d, k):
    try:
        return d[k]
    except ValueError:
        return "first"
    except KeyError:
        return "second"

def get_named(d, k):
    try:
        return d[k]
    except KeyError as e:
        return "named"

def get_named_used(d, k):
    try:
        return d[k]
    except KeyError as e:
        return e.args

def loop_continue(d, ks):
    n = 0
    for k in ks:
        try:
            v = d[k]
        except KeyError:
            continue
        n += v
    return n

def loop_break(d, ks):
    n = 0
    for k in ks:
        try:
            v = d[k]
        except KeyError:
            break
        n += v
    return n

def loop_else_finally(d, ks):
    out = []
    for k in ks:
        try:
            v = d[k]
        except KeyError:
            v = -1
        else:
            v += 100
        finally:
            out.append(k)
        out.append(v)
    return out

def index_pass(xs, i):
    try:
        return xs[i]
    except IndexError:
        pass
    return "miss"

def plain():
    d = {"a": 1, 2: 3}
    xs = [10, 20]
    shapes = set()
    for i in range(N):
        shapes.add((
            get_pass(d, "a"), get_pass(d, "b"), get_assign(d, "b", 7), get_assign(d, "a", 7),
            get_const(d, "zz"), get_return(d, "zz"), get_return_neg(d, 5), get_return_local(d, 5, "dflt"),
            get_bare(d, "q"), get_exception(d, "q"), get_lookup(d, "q"), get_tuple(d, "q"),
            get_tuple(xs, 9), get_tuple(xs, 1), get_second(d, "q"), get_named(d, "q"),
            get_named_used(d, "q"), loop_continue(d, ["a", "b", 2, "c"]), loop_break(d, ["a", "b", 2]),
            tuple(loop_else_finally(d, ["a", "b"])), index_pass(xs, 5), index_pass(xs, -3),
            index_pass((1, 2), 2), index_pass("ab", 2), index_pass(xs, 0),
            sys.exception(),
        ))
        try:
            get_wrong(d, "q")
        except KeyError as e:
            shapes.add(("wrong", e.args, tb_names(e)))
    for s in sorted(shapes, key=repr):
        print("plain", s)
plain()

# ---- what a handler's body may observe -------------------------------------

def overwrite_finalized(d, k):
    x = Noisy("local")
    try:
        x = d[k]
    except KeyError:
        x = None
    log.append(("after", type(sys.exception()).__name__))
    return x

def overwrite_shared(d, k, keep):
    x = keep
    try:
        x = d[k]
    except KeyError:
        x = None
    return x

def unbound_read(d, k):
    try:
        x = d[k]
    except KeyError:
        x = y
    y = 1
    return x

def finalizers():
    d = {}
    shapes = set()
    keep = Noisy("kept")
    for i in range(N):
        del log[:]
        overwrite_finalized(d, "k")
        shapes.add(tuple(log))
        del log[:]
        overwrite_shared(d, "k", keep)
        shapes.add(tuple(log))
        try:
            unbound_read(d, "k")
        except UnboundLocalError as e:
            shapes.add(("unbound", type(e.__context__).__name__, e.__context__.args, tb_names(e)))
    del log[:]
    for s in sorted(shapes, key=repr):
        print("finalizers", s)
finalizers()

# ---- exceptions with a life of their own ------------------------------------

class Loud(Exception):
    def __del__(self):
        log.append(("loud dies", self.args, type(sys.exception()).__name__))

class Counted(Exception):
    made = 0
    def __init__(self, *args):
        Counted.made += 1
        super().__init__(*args)

def raise_loud(i):
    local = Noisy("callee local")
    raise Loud(i & 1)

def catch_loud(i):
    x = 0
    try:
        raise_loud(i)
    except Loud:
        x = 5
    log.append(("past", x))

def catch_inline(i):
    try:
        raise Loud(i & 1)
    except Loud:
        pass
    log.append("past inline")

def catch_counted():
    try:
        raise Counted(1)
    except Counted:
        pass

STORED = KeyError("stored")

def catch_stored():
    try:
        raise STORED
    except KeyError:
        pass

REFS = []

class Weak(Exception):
    def __init__(self):
        REFS.append(weakref.ref(self))

def catch_weak(refs):
    try:
        raise Weak()
    except Weak:
        pass
    return REFS[-1]() is None

def lives():
    shapes = set()
    refs = []
    for i in range(N):
        del log[:]
        catch_loud(i)
        shapes.add(("callee", tuple(log)))
        del log[:]
        catch_inline(i)
        shapes.add(("inline", tuple(log)))
        catch_counted()
        catch_stored()
        if i < 50:
            shapes.add(("weak", catch_weak(refs)))
    del log[:]
    n = 0
    tb = STORED.__traceback__
    while tb is not None:
        n += 1
        tb = tb.tb_next
    print("counted", Counted.made, "stored tb", n, STORED.__context__)
    for s in sorted(shapes, key=repr):
        print("lives", s)
lives()

# ---- handlers inside handlers ------------------------------------------------

def nested(d):
    out = []
    try:
        raise ValueError("outer")
    except ValueError as outer:
        try:
            d["k"]
        except KeyError:
            pass
        out.append(sys.exception() is outer)
        try:
            d["k"]
        except KeyError:
            out.append(type(sys.exception()).__name__)
        out.append(sys.exception() is outer)
        try:
            try:
                d["k"]
            except KeyError:
                pass
            raise TypeError("inner")
        except TypeError as inner:
            out.append((type(inner.__context__).__name__, inner.__context__ is outer))
    out.append(sys.exception())
    return out

def both_blind(d, xs):
    try:
        try:
            return d["k"]
        except IndexError:
            return "inner"
    except KeyError:
        return "outer"

def blind_in_gen(d, ks):
    for k in ks:
        try:
            yield d[k]
        except KeyError:
            yield "miss"
        try:
            v = d[k]
        except KeyError:
            v = None
        yield v

def nests():
    d = {"a": 1}
    shapes = set()
    for i in range(N):
        shapes.add(repr(nested(d)))
        shapes.add(both_blind(d, []))
        shapes.add(tuple(blind_in_gen(d, ["a", "b"])))
    for s in sorted(shapes, key=repr):
        print("nests", s)
nests()

# ---- names that move ---------------------------------------------------------

def by_global(d):
    try:
        return d["k"]
    except Target:
        return "caught"

Target = KeyError

def moving():
    global Target
    d = {}
    out = []
    def note(i, r):
        if not out or out[-1][1] != r:
            out.append((i, r))
    for i in range(N):
        if i == N // 3:
            Target = ValueError
        if i == N // 3 + 50:
            Target = (ValueError, LookupError)
        if i == N // 3 + 100:
            Target = 5
        if i == N // 3 + 150:
            Target = (KeyError, 5)
        if i == N // 3 + 200:
            Target = KeyError
        try:
            r = by_global(d)
        except KeyError:
            r = "escaped"
        except TypeError as e:
            r = "TypeError: " + str(e)
        note(i, r)
    print("moving", out)
moving()

def shadow_builtin():
    import builtins
    d = {}
    out = []
    saved = builtins.KeyError
    for i in range(N):
        if i == N // 2:
            builtins.KeyError = ValueError
        if i == N // 2 + 50:
            builtins.KeyError = saved
        try:
            r = get_pass(d, "k")
        except saved:
            r = "escaped"
        if not out or out[-1][1] != r:
            out.append((i, r))
    builtins.KeyError = saved
    print("shadow", out)
shadow_builtin()

# ---- other raisers -----------------------------------------------------------

class Missing(dict):
    def __missing__(self, key):
        raise KeyError("from missing " + key)

class Getter:
    def __getitem__(self, key):
        raise KeyError(key)
    def __getattr__(self, name):
        raise AttributeError(name)

def attr_pass(o):
    try:
        return o.nothing
    except AttributeError:
        pass
    return "no attr"

def next_pass(it):
    try:
        return next(it)
    except StopIteration:
        return "done"

def int_pass(s):
    try:
        return int(s)
    except ValueError:
        return "bad"

def pop_pass(xs):
    try:
        return xs.pop()
    except IndexError:
        return "empty"

def div_pass(a, b):
    try:
        return a // b
    except ZeroDivisionError:
        return "zero"

def call_pass(f):
    try:
        return f()
    except TypeError:
        return "type"

def unpack_pass(xs):
    try:
        a, b = xs
    except ValueError:
        a = b = None
    return a, b

class Plain:
    pass

def others():
    shapes = set()
    g = Getter()
    for i in range(N):
        shapes.add((
            get_pass(Missing(), "k"), get_pass(g, "k"), attr_pass(g), attr_pass(Plain()),
            attr_pass(5), next_pass(iter(())), next_pass(iter([4])), int_pass("x"), int_pass("12"),
            pop_pass([]), pop_pass([1]), div_pass(1, 0), div_pass(7, 2), call_pass(lambda x: x),
            unpack_pass([1]), unpack_pass([1, 2]), get_tuple({}, "a"), get_exception([], 3),
        ))
    for s in sorted(shapes, key=repr):
        print("others", s)
others()

# ---- observers ---------------------------------------------------------------

def traced():
    events = []
    def tracer(frame, event, arg):
        if frame.f_code.co_name == "get_pass":
            events.append((event, frame.f_lineno - frame.f_code.co_firstlineno))
        return tracer
    d = {}
    for i in range(N):
        get_pass(d, "k")
    sys.settrace(tracer)
    get_pass(d, "k")
    sys.settrace(None)
    for i in range(N):
        get_pass(d, "k")
    print("traced", events)
traced()

def frames():
    d = {}
    shapes = set()
    def probe():
        try:
            d["k"]
        except KeyError:
            pass
        f = sys._getframe()
        return f.f_lineno - f.f_code.co_firstlineno, sorted(f.f_locals), sys.exception()
    for i in range(N):
        shapes.add(repr(probe()))
    print("frames", sorted(shapes))
frames()

def stack_items(d, seqs):
    out = []
    try:
        for s in seqs:
            for k in s:
                out.append(d[k])
    except KeyError:
        pass
    return out

def gen_on_stack(d):
    def g():
        try:
            yield "a"
            yield "b"
        finally:
            log.append("gen closed")
    try:
        for k in g():
            d[k]
    except KeyError:
        pass
    log.append("after")

def stacks():
    d = {"a": 1}
    shapes = set()
    for i in range(N):
        shapes.add(tuple(stack_items(d, [["a"], ["a", "b", "a"]])))
        del log[:]
        gen_on_stack(d)
        shapes.add(tuple(log))
    del log[:]
    for s in sorted(shapes, key=repr):
        print("stacks", s)
stacks()

# ---- raising callees under a blind clause -----------------------------------

class Stop(Exception):
    pass

class StopLoud(Exception):
    def __del__(self):
        log.append(("stoploud dies", type(sys.exception()).__name__))

def fail(x):
    raise Stop(x)

def fail_with_locals(tag):
    a = Noisy(tag + " a")
    b = Noisy(tag + " b")
    raise StopLoud(tag)

def fail_arg(n):
    raise Stop

def fail_deep(n):
    if n == 0:
        raise Stop(n)
    return fail_deep(n - 1)

def fail_finally(x):
    try:
        raise Stop(x)
    finally:
        log.append("finally")

def fail_varargs(*args, **kw):
    raise Stop(args)

def fail_closure(x):
    def inner():
        raise Stop(x)
    return inner()

KEPT = Stop("kept")

def fail_kept():
    raise KEPT

class Thing:
    def __init__(self, bad=False):
        if bad:
            raise Stop("init")
    def method(self, x):
        raise Stop(x)
    @property
    def prop(self):
        raise Stop("prop")
    def __eq__(self, other):
        raise Stop("eq")
    __hash__ = None

def call_pass(f, *args):
    x = "before"
    try:
        f(*args)
    except Stop:
        x = "caught"
    return x

def call_direct(x):
    r = 0
    try:
        fail(x)
    except Stop:
        r = 1
    try:
        fail_arg(Noisy("arg"))
    except Stop:
        r += 2
    log.append("between")
    try:
        fail_with_locals("w")
    except StopLoud:
        r += 4
    log.append("after loud")
    try:
        fail_deep(3)
    except Stop:
        r += 8
    try:
        fail_finally(x)
    except Stop:
        r += 16
    try:
        fail_varargs(1, 2, k=3)
    except Stop:
        r += 32
    try:
        fail_closure(x)
    except Stop:
        r += 64
    try:
        fail_kept()
    except Stop:
        r += 128
    return r

def call_methods(t):
    r = []
    try:
        t.method(1)
    except Stop:
        r.append("method")
    try:
        t.prop
    except Stop:
        r.append("prop")
    try:
        t == 1
    except Stop:
        r.append("eq")
    try:
        Thing(True)
    except Stop:
        r.append("init")
    try:
        Thing.method(t, 2)
    except (Stop, TypeError):
        r.append("unbound")
    try:
        fail(x=5)
    except Stop:
        r.append("kw")
    return r

def call_in_loop(n):
    total = 0
    for i in range(n):
        try:
            fail(i)
        except Stop:
            continue
        total += 1
    return total

def call_returns(x):
    try:
        return fail(x)
    except Stop:
        return -1

def call_gen(n):
    for i in range(n):
        try:
            fail(i)
        except Stop:
            pass
        yield i

def call_wrong(x):
    try:
        fail(x)
    except KeyError:
        return "wrong"

def callees():
    shapes = set()
    t = Thing()
    for i in range(N):
        del log[:]
        r = call_direct(i & 3)
        shapes.add((r, tuple(log)))
        del log[:]
        shapes.add(tuple(call_methods(t)))
        shapes.add((call_pass(fail, 1), call_pass(len, ()), call_in_loop(3), call_returns(i & 1),
                    tuple(call_gen(2)), sys.exception()))
        try:
            call_wrong(1)
        except Stop as e:
            shapes.add(("wrong", e.args, tb_names(e)))
    n = 0
    tb = KEPT.__traceback__
    while tb is not None:
        n += 1
        tb = tb.tb_next
    print("kept tb", n)
    for s in sorted(shapes, key=repr):
        print("callees", s)
callees()

# ---- attribute misses ---------------------------------------------------------

class Slotted:
    __slots__ = ("a", "b")

class Holder:
    def __init__(self):
        self.o = Plain()
        self.s = Slotted()

class Hooked:
    def __getattr__(self, name):
        if name == "yes":
            return 1
        raise AttributeError(name)

def attr_local(o):
    try:
        v = o.nothing
    except AttributeError:
        v = "miss"
    return v

def attr_chain(h):
    try:
        return h.o.nothing
    except AttributeError:
        return "chain miss"

def attr_slot(h):
    try:
        return h.s.a
    except AttributeError:
        return "slot miss"

def attr_temp_blind():
    x = 0
    try:
        x = Noisy("temp").nothing
    except AttributeError:
        x = 1
    log.append(("x", x))
    return x

def attr_deep(o, xs):
    try:
        return [1, xs, o.nothing]
    except AttributeError:
        return "deep miss"

def attr_wrong(o):
    try:
        return o.nothing
    except KeyError:
        return "wrong"

def attr_method(o):
    try:
        return o.nothing()
    except AttributeError:
        return "method miss"

def attrs():
    shapes = set()
    h = Holder()
    p = Plain()
    for i in range(N):
        if i == N // 2:
            p.nothing = "found"
            h.o.nothing = "found too"
            h.s.a = 3
        del log[:]
        shapes.add((attr_local(p), attr_chain(h), attr_slot(h), attr_temp_blind(), attr_deep(Plain(), [2]),
                    attr_local(Hooked()), attr_local(5), attr_local(None), attr_method(Plain()),
                    attr_local(Slotted()), tuple(log), sys.exception()))
        try:
            attr_wrong(Plain())
        except AttributeError as e:
            shapes.add(("wrong", e.args, e.name, type(e.obj).__name__, tb_names(e)))
    for s in sorted(shapes, key=repr):
        print("attrs", s)
attrs()

# ---- raises with operands under them ------------------------------------------

def ident(*args):
    return args

def depth_list(d, o, xs):
    try:
        return [1, xs, d["k"], o]
    except KeyError:
        return "list"

def depth_tuple(d, o, xs):
    try:
        return (xs, o, 2.5, xs[5])
    except IndexError:
        return "tuple"

def depth_binop(d, a):
    try:
        return a + a * d["k"]
    except KeyError:
        return "binop"

def depth_call(d, o):
    try:
        return ident(1, o, d["k"], o.nothing)
    except KeyError:
        return "call key"
    except AttributeError:
        return "call attr"

class Tagged:
    def __del__(self):
        log.append("operand dies")

def depth_call_attr(d, o):
    try:
        return ident(Tagged(), o, o.nothing)
    except AttributeError:
        return "call attr"

def depth_loops(d, rows):
    n = 0
    for row in rows:
        for k in row:
            try:
                n += d[k] + len(row)
            except KeyError:
                n -= 1
    return n

def depth_comp(d, ks):
    try:
        return [d[k] for k in ks]
    except KeyError:
        return "comp"

def depth_with(d):
    class CM:
        def __enter__(self):
            return self
        def __exit__(self, *exc):
            log.append(("exit", exc[0].__name__ if exc[0] else None))
            return False
    try:
        with CM():
            d["k"]
    except KeyError:
        pass
    return "with"

def depth_fstring(d, o):
    try:
        return f"{o!r:>4}{d['k']}"
    except KeyError:
        return "fstring"

def depths():
    shapes = set()
    d = {"a": 1}
    o = Plain()
    xs = [1, 2]
    for i in range(N):
        del log[:]
        shapes.add((depth_list(d, o, xs), depth_tuple(d, o, xs), depth_binop(d, 3), depth_call(d, o),
                    depth_call(d, 5), depth_call_attr(d, o), depth_loops(d, [["a", "b"], ["c", "a", "a"]]),
                    depth_comp(d, "ab"), depth_comp(d, "aa") == [1, 1], depth_with(d), depth_fstring(d, 7),
                    tuple(log), sys.exception()))
    del log[:]
    for s in sorted(shapes, key=repr):
        print("depths", s)
depths()

# ---- raise statements under a blind clause --------------------------------------

def raise_class():
    try:
        raise KeyError
    except KeyError:
        return "class"

def raise_inst(x):
    try:
        raise ValueError(x)
    except ValueError:
        return "inst"

def raise_from(x):
    try:
        raise ValueError(x) from None
    except ValueError:
        return "from"

def raise_kept(e):
    try:
        raise e
    except ValueError:
        return "kept"

def raise_wrong():
    try:
        raise KeyError
    except ValueError:
        return "wrong"

def raise_base():
    try:
        raise StopIteration
    except Exception:
        return "base"

def raise_loud():
    x = 0
    try:
        raise Loud("s")
    except Loud:
        x = 1
    log.append(("x", x))
    return x

def raise_user_class():
    try:
        raise Stop
    except Stop:
        return "user class"

def raise_counted():
    try:
        raise Counted
    except Counted:
        return "counted"

def raise_group():
    try:
        raise ExceptionGroup("g", [ValueError(1)])
    except ExceptionGroup:
        return "group"

def raise_in_loop(n):
    t = 0
    for i in range(n):
        try:
            raise IndexError
        except IndexError:
            continue
        t += 1
    return t

def raise_nonexc():
    try:
        raise 5
    except TypeError:
        return "nonexc"

def raise_in_handler():
    try:
        raise ValueError("outer")
    except ValueError as outer:
        try:
            raise KeyError
        except KeyError:
            pass
        return sys.exception() is outer

def raises():
    shapes = set()
    kept = ValueError("kept")
    before = Counted.made
    for i in range(N):
        del log[:]
        shapes.add((raise_class(), raise_inst(i & 1), raise_from(1), raise_kept(kept), raise_base(),
                    raise_loud(), raise_user_class(), raise_counted(), raise_group(), raise_in_loop(3),
                    raise_nonexc(), raise_in_handler(), tuple(log), sys.exception()))
        try:
            raise_wrong()
        except KeyError as e:
            shapes.add(("wrong", e.args, tb_names(e)))
    del log[:]
    n = 0
    tb = kept.__traceback__
    while tb is not None:
        n += 1
        tb = tb.tb_next
    print("raises kept tb", n, kept.__context__, "counted", Counted.made - before)
    for s in sorted(shapes, key=repr):
        print("raises", s)
raises()

# ---- classes named by closure variables and locals -----------------------------

def closures():
    class Inner(Exception):
        pass

    Moving = KeyError
    default = "from cell"

    def thrower(n):
        if n:
            raise Inner(n)
        return 0

    def by_cell(n):
        try:
            return thrower(n)
        except Inner:
            return default

    def by_moving_cell(d):
        try:
            return d["k"]
        except Moving:
            return "moving"

    def by_local(d, cls):
        try:
            return d["k"]
        except cls:
            return "local"

    def by_pair(d, cls):
        try:
            return d["k"]
        except (cls, Inner):
            return "pair"

    def by_unbound(d):
        try:
            return d["k"]
        except Later:
            return "later"

    out = []
    d = {}
    for i in range(N):
        if i == N // 2:
            Moving = ValueError
        if i == N // 2 + 50:
            Moving = (ValueError, LookupError)
        if i == N // 2 + 100:
            default = "rebound"
        try:
            m = by_moving_cell(d)
        except KeyError:
            m = "escaped"
        try:
            u = by_unbound(d)
        except NameError as e:
            u = type(e.__context__).__name__
        try:
            w = by_local(d, IndexError)
        except KeyError:
            w = "local escaped"
        try:
            x = by_local(d, 3)
        except TypeError:
            x = "local TypeError"
        r = (by_cell(1), by_cell(0), m, u, by_local(d, KeyError), w, x, by_pair(d, LookupError),
             sys.exception())
        if not out or out[-1][1] != r:
            out.append((i, r))
    Later = KeyError
    out.append(by_unbound(d))
    for s in out:
        print("closures", s)
closures()
gc.collect()
print("done")


EXPECTED = r"""
plain ('wrong', ('q',), ('plain', 'get_wrong'))
plain (1, 'miss', 7, 1, 0, None, -1, 'dflt', 'bare', 'exc', 'lookup', 'either', 'either', 20, 'second', 'named', ('q',), 4, 1, ('a', 101, 'b', -1), 'miss', 'miss', 'miss', 'miss', 10, None)
finalizers ('unbound', 'KeyError', ('k',), ('finalizers', 'unbound_read'))
finalizers (('del', 'local', 'KeyError'), ('after', 'NoneType'))
finalizers ()
counted 3000 stored tb 3000 None
lives ('callee', (('loud dies', (0,), 'NoneType'), ('del', 'callee local', 'NoneType'), ('past', 5)))
lives ('callee', (('loud dies', (1,), 'NoneType'), ('del', 'callee local', 'NoneType'), ('past', 5)))
lives ('inline', (('loud dies', (0,), 'NoneType'), 'past inline'))
lives ('inline', (('loud dies', (1,), 'NoneType'), 'past inline'))
lives ('weak', True)
nests [True, 'KeyError', True, ('ValueError', True), None]
nests outer
nests (1, 1, 'miss', None)
moving [(0, 'caught'), (1000, 'escaped'), (1050, 'caught'), (1100, 'TypeError: catching classes that do not inherit from BaseException is not allowed'), (1200, 'caught')]
shadow [(0, 'miss'), (1500, 'escaped'), (1550, 'miss')]
others ('miss', 'miss', 'no attr', 'no attr', 'no attr', 'done', 4, 'bad', 12, 'empty', 1, 'zero', 3, 'type', (None, None), (1, 2), 'either', 'exc')
traced [('call', 0), ('line', 1), ('line', 2), ('exception', 2), ('line', 3), ('line', 4), ('line', 5), ('return', 5)]
frames ["(6, ['d', 'f'], None)"]
stacks ('gen closed', 'after')
stacks (1, 1)
kept tb 6000
callees ('caught', 'before', 0, -1, (0, 1), None)
callees ('method', 'prop', 'eq', 'init', 'unbound', 'kw')
callees ('wrong', (1,), ('callees', 'call_wrong', 'fail'))
callees (255, (('del', 'arg', 'NoneType'), 'between', ('stoploud dies', 'NoneType'), ('del', 'w b', 'NoneType'), ('del', 'w a', 'NoneType'), 'after loud', 'finally'))
attrs ('found', 'found too', 3, 1, 'deep miss', 'miss', 'miss', 'miss', 'method miss', 'miss', (('del', 'temp', 'NoneType'), ('x', 1)), None)
attrs ('miss', 'chain miss', 'slot miss', 1, 'deep miss', 'miss', 'miss', 'miss', 'method miss', 'miss', (('del', 'temp', 'NoneType'), ('x', 1)), None)
attrs ('wrong', ("'Plain' object has no attribute 'nothing'",), 'nothing', 'Plain', ('attrs', 'attr_wrong'))
depths ('list', 'tuple', 'binop', 'call key', 'call key', 'call attr', 9, 'comp', True, 'with', 'fstring', ('operand dies', ('exit', 'KeyError')), None)
raises kept tb 3000 None counted 3000
raises ('class', 'inst', 'from', 'kept', 'base', 1, 'user class', 'counted', 'group', 0, 'nonexc', True, (('loud dies', ('s',), 'NoneType'), ('x', 1)), None)
raises ('wrong', (), ('raises', 'raise_wrong'))
closures (0, ('from cell', 0, 'moving', 'KeyError', 'local', 'local escaped', 'local TypeError', 'pair', None))
closures (1500, ('from cell', 0, 'escaped', 'KeyError', 'local', 'local escaped', 'local TypeError', 'pair', None))
closures (1550, ('from cell', 0, 'moving', 'KeyError', 'local', 'local escaped', 'local TypeError', 'pair', None))
closures (1600, ('rebound', 0, 'moving', 'KeyError', 'local', 'local escaped', 'local TypeError', 'pair', None))
closures later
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
