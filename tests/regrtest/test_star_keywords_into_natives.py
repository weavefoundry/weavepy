"""`f(*args, **kwargs)` and `f(*args, name=value)` of a native callee (a
builtin function, a native method bound to its receiver, a builtin class),
warm enough to run from compiled code, keep the call's semantics: the
keywords reach the callee by name, its errors are the general call's, code
it calls back sees the forwarding frame at the call's line, and neither
the tuple nor the caller's own dictionary is changed. Likewise a forward
of no keywords to a Python callee that collects `**kwargs` itself."""
import collections
import io
import sys


def fwd(f, *a, **k):
    return f(*a, **k)


def lit_print(out, *a):
    return print(*a, file=out, sep="-")


def lit_max(*a):
    return max(*a, key=abs)


def lit_sorted(*a):
    return sorted(*a, reverse=True)


class Err(Exception):
    def __init__(self, *a, **k):
        super().__init__(*a, **k)


class Table(dict):
    def __init__(self, *a, **k):
        super().__init__(*a, **k)


class Ordered(collections.OrderedDict):
    def __init__(self, *a, **k):
        super().__init__(*a, **k)


def deco(fn):
    def wrapper(*a, **k):
        return fn(*a, **k)

    return wrapper


@deco
def takes_kw(a, b=2, **kw):
    return a, b, kw


@deco
def takes_star(*a, **kw):
    return a, kw


class M:
    def m(self, a=1, **kw):
        return a, kw

    def f(self, *a, **k):
        return self.m(*a, **k)


seen = []


def key_looking_up(v):
    f = sys._getframe(1)
    seen.append((f.f_code.co_name, f.f_lineno))
    return -v


def fwd_marked(f, *a, **k):
    return f(*a, **k)  # MARK


MARK_LINE = fwd_marked.__code__.co_firstlineno + 1


class Dropped:
    log = []

    def __init__(self, n):
        self.n = n

    def __del__(self):
        Dropped.log.append(self.n)


def one_round(i):
    xs = [3, 1, 2]
    assert fwd(sorted, xs, reverse=True) == [3, 2, 1]
    assert fwd(sorted, xs, key=lambda v: -v) == [3, 2, 1]
    assert fwd(dict, a=1, b=i) == {"a": 1, "b": i}
    assert fwd(dict, [("z", 0)], a=1) == {"z": 0, "a": 1}
    assert fwd(int, "12", base=8) == 10
    assert fwd(max, xs, key=None) == 3
    assert fwd(max, xs, default=0, key=lambda v: -v) == 1
    assert list(fwd(enumerate, xs, start=1)) == [(1, 3), (2, 1), (3, 2)]
    assert fwd("a b c".split, maxsplit=1) == ["a", "b c"]
    assert fwd("a b c".split, " ", maxsplit=1) == ["a", "b c"]
    d = {}
    assert fwd(d.update, {"z": 0}, a=1, b=2) is None
    assert d == {"z": 0, "a": 1, "b": 2}
    assert fwd(b"abc".decode, errors="strict") == "abc"
    ys = list(xs)
    fwd(ys.sort, reverse=True)
    assert ys == [3, 2, 1]
    out = io.StringIO()
    lit_print(out, "x", i)
    assert out.getvalue() == "x-%d\n" % i
    assert lit_max(3, -4, 2) == -4
    assert lit_sorted(xs) == [3, 2, 1]
    assert Table(a=i) == {"a": i} and type(Table(a=i)) is Table
    assert Table({"q": 1}, a=i) == {"q": 1, "a": i}
    assert Table() == {}
    assert list(Ordered(a=1, b=2).items()) == [("a", 1), ("b", 2)]
    assert list(Ordered().items()) == []
    assert fwd(collections.OrderedDict, a=1) == {"a": 1}
    assert fwd(str, b"abc", encoding="ascii") == "abc"
    assert fwd(getattr, "", "upper", None) is not None
    assert Err("x").args == ("x",)

    # The callee's own errors.
    for call, exc in (
        (lambda: Err("x", bad=1), TypeError),
        (lambda: fwd(sorted, xs, nope=1), TypeError),
        (lambda: fwd(int, "zz", base=8), ValueError),
        (lambda: fwd(sorted, xs, key=lambda v: 1 // 0), ZeroDivisionError),
        (lambda: fwd(d.update, 1, a=2), TypeError),
        (lambda: fwd(sorted, xs, **{1: 2}), TypeError),
    ):
        try:
            call()
        except exc:
            pass
        else:
            raise AssertionError("no %s" % exc.__name__)

    # The caller's own dictionary and tuple are only read.
    k = {"reverse": True}
    a = (xs,)
    assert fwd(sorted, *a, **k) == [3, 2, 1]
    assert k == {"reverse": True} and a == (xs,)

    # A dictionary the callee changes while it runs (a key function that
    # writes to the forwarded mapping's source).
    src = {"key": None}

    def poke(v):
        src["later"] = v
        return v

    src["key"] = poke
    assert sorted(*a, **src) == [1, 2, 3]
    del src["later"]

    # Code the callee calls back sees the forwarding frame, at its line.
    del seen[:]
    assert fwd_marked(sorted, xs, key=key_looking_up) == [3, 2, 1]
    assert seen == [("fwd_marked", MARK_LINE)] * 3, seen

    # An argument only the call holds dies when the call ends.
    del Dropped.log[:]
    assert fwd(isinstance, Dropped(i), Dropped) is True
    assert fwd(dict, a=Dropped(-i)) is not None
    assert Dropped.log == [i, -i], Dropped.log

    # No keywords, to Python callees that collect them.
    assert takes_kw(1) == (1, 2, {})
    assert takes_kw(1, 3) == (1, 3, {})
    assert takes_kw(1, x=5) == (1, 2, {"x": 5})
    assert takes_kw(a=1) == (1, 2, {})
    assert takes_star() == ((), {})
    assert takes_star(1, 2) == ((1, 2), {})
    o = M()
    assert o.f() == (1, {})
    assert o.f(7) == (7, {})
    assert o.f(7, z=1) == (7, {"z": 1})
    for call in (lambda: takes_kw(), lambda: takes_kw(1, 2, 3), lambda: o.f(1, 2)):
        try:
            call()
        except TypeError:
            pass
        else:
            raise AssertionError("no TypeError")
    # A collected mapping is the callee's own each time.
    m1 = takes_kw(1)[2]
    m1["mine"] = 1
    assert takes_kw(1)[2] == {}


# Past the frame JIT's thresholds, so later rounds run compiled code.
for i in range(1, 2500):
    one_round(i)
print("ok")
