"""Global names that a store rebinds in place, at each shape of use.

Code that has seen a name hold one function or class, and has a shorter way
for it (`len(x)`, `type(x) is C`, `str(x)`, `C.K`), must ask again what the
name holds: a store over a binding leaves everything else of the module's
namespace as it was.
"""
import math
import types
import unittest

R = range
class K:
    n = 1
    def __len__(self): return 2
    def m(self): return "km"
k = K()
class C1:
    K = "c1"
    def __init__(self, *a): self.a = a
    def m(self): return "m1"
    @staticmethod
    def s(*a): return "s1"
    @classmethod
    def c(cls, *a): return "k1"
    def __repr__(self): return "C1"
class C2(C1):
    K = "c2"
    def m(self): return "m2"
    @staticmethod
    def s(*a): return "s2"
    @classmethod
    def c(cls, *a): return "k2"
    def __repr__(self): return "C2"
def f1(*a): return ("f1", a)
def f2(*a): return ("f2", a)
def g1(x=0, y=1, z=2): return ("g1", x)
def g2(x=0, y=1, z=2): return ("g2", x)
def h1(x): return x
def h2(x): return [x]
lam = lambda x: -1 if x is None else 7
M1 = types.ModuleType("M1"); M1.v = "M1v"; M1.fn = f1
M2 = types.ModuleType("M2"); M2.v = "M2v"; M2.fn = f2
CALL = ["NAME(x)", "NAME(x) is None", "[NAME(x), 1]", "(NAME(x), NAME(x))", "r and NAME(x)", "x if NAME(x) else 0"]
ATTR = ["NAME.K", "NAME.m(k)", "NAME.s(x)", "NAME.c(x)", "NAME(x).m()", "NAME(x).K", "type(k) is NAME", "isinstance(k, NAME)", "isinstance(c1, NAME)", "type(c1) is NAME", "isinstance(c1, (int, NAME))", "type(c1) in (int, NAME)", "type(c1) == NAME"]
VAL = ["NAME", "NAME == x", "x is NAME", "[NAME]", "f'{NAME}'", "str(NAME)", "(NAME, x)"]
groups = [
    (CALL, [str, f1, int, g1, f2, lam, float, h1, h2, repr, g2, len, C1, id, bool, type, C2, list], ["12", "345"]),
    (["NAME(x, 'n')", "NAME(x, 'zz', 3)"], [getattr, f1, (lambda *a: 0), f2], [k]),
    (["NAME(x, 'n')"], [hasattr, getattr, f1], [k]),
    (["NAME(x, str)", "NAME(x, (str, int))"], [isinstance, f1, (lambda a, b: 5), g1], ["a", 3]),
    (["NAME(x) is str", "NAME(x) == int", "NAME(x) in (str, int)", "NAME(x) not in (str, int)", "NAME(x) is not str"], [type, h1, f1, (lambda x: int)], ["a", 3, str]),
    (ATTR, [C1, C2], ["a"]),
    (["NAME.v", "NAME.fn(x)"], [M1, M2], ["a"]),
    (["NAME.floor(x)", "NAME.pi"], [math, types.SimpleNamespace(floor=f1, pi=4)], [2.5]),
    (VAL, [1, "a", 2.5, None, (1, 2), f1, C1, [3], True, 10**30], ["a", 1]),
]
SRC = """
def put(v):
    global NAME
    NAME = v
def plain(x, n):
    r = None
    for _ in R(n):
        r = 1
        r = EXPR
    return r
def genf(x, n):
    yield 0
    for _ in R(n):
        r = 1
        yield EXPR
def leaf(x):
    r = 1
    return EXPR
def nested(x, n):
    r = None
    for _ in R(n):
        r = leaf(x)
    return r
def comp(x, n):
    r = 1
    return [EXPR for _ in R(n)][-1]
def gexp(x, n):
    r = 1
    return list(EXPR for _ in R(n))[-1]
def drive(x, n):
    for r in genf(x, n): pass
    return r
class Obj:
    def meth(self, x):
        r = 1
        return EXPR
o = Obj()
def meth(x, n):
    r = None
    for _ in R(n):
        r = o.meth(x)
    return r
def mid(x, n):
    # rebound in the middle of its loops
    out = []
    for v in VALUES:
        put(v)
        for _ in R(n):
            r = 1
            y = EXPR
        out.append(y)
    return out
def midg(x, n):
    out = []
    it = genf(x, n * len_(VALUES))
    next(it)
    for v in VALUES:
        put(v)
        for _ in R(n):
            y = next(it)
        out.append(y)
    return out
"""


def same(a, b):
    return type(a) is type(b) and (a == b or repr(a) == repr(b))


def outcome(f, *args):
    try:
        return f(*args)
    except Exception as e:
        return ("raises", type(e).__name__)


class Rebound(unittest.TestCase):
    def check(self, exprs, values, xs):
        for e in exprs:
            ns = {"R": range, "len_": len, "k": k, "c1": C1(),
                  "VALUES": values, "NAME": values[0]}
            exec(SRC.replace("EXPR", e), ns)
            code = compile("r = 1\nres = " + e, "fresh", "exec")

            def fresh(v, x):
                own = {"k": k, "c1": ns["c1"], "NAME": v, "x": x}
                exec(code, own)
                return own["res"]

            for x in xs:
                want = [outcome(fresh, v, x) for v in values]
                for shape in ("plain", "drive", "nested", "comp", "gexp",
                              "meth"):
                    for v, w in list(zip(values, want)) * 3:
                        ns["put"](v)
                        for n in (90, 3):
                            got = outcome(ns[shape], x, n)
                            self.assertTrue(
                                same(got, w), (e, shape, v, x, got, w))
                ok = [(v, w) for v, w in zip(values, want)
                      if not (isinstance(w, tuple) and w[:1] == ("raises",))]
                ns["VALUES"] = [v for v, _ in ok]
                for shape in ("mid", "midg"):
                    for n in (90, 2, 1) * 3:
                        for got, (v, w) in zip(ns[shape](x, n), ok):
                            self.assertTrue(
                                same(got, w), (e, shape, v, x, got, w))


for i, group in enumerate(groups):
    def test(self, group=group):
        self.check(*group)
    setattr(Rebound, f"test_group_{i}", test)


if __name__ == "__main__":
    unittest.main()
