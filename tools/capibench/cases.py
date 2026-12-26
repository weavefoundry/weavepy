"""Operations that end in a C extension, each run N times in a loop.

    cases.py DIR all|time|list|NAME N

DIR has the three extensions (see build.sh). `run.py` times the cases;
instruction counters want one NAME a process, at two values of N.
"""

import sys
import threading
import time

DIR, NAME, N = sys.argv[1], sys.argv[2], int(sys.argv[3])
sys.path.insert(0, DIR)

import arrays
import functions
import methods


def make_env():
    """The names that the statements below use."""

    def total(a, axis=None, dtype=None, out=None, keepdims=False,
              initial=1, where=True):
        return arrays.add.reduce(a, axis, dtype, out, keepdims, initial, where)

    arrays.set_sum(total)
    for _ in range(4):
        arrays.hold()
    a = arrays.array([float(i) for i in range(10)])
    b = arrays.array([2.0] * 10)
    lock, rlock = threading.Lock(), threading.RLock()

    class Sub(methods.Gen):
        def twice(self):
            return self.random() + self.next()

    class Box:
        pass

    box = Box()
    box.a, box.gen = a, methods.Gen(lock)
    return dict(
        arrays=arrays, a=a, b=b, f=a[3], g=a[2], ndarray=arrays.ndarray,
        add=arrays.add, reduce=arrays.add.reduce, half=arrays.half,
        dtype=a.dtype, three=[1.0, 2.0, 3.0], args=(a,), box=box,
        thousand=[float(i) for i in range(1000)], total=total,
        lookup={a[3]: 1}, pair=arrays.array([1.0, 2.0]),
        gen=box.gen, slow=methods.Gen(rlock), sub=Sub(lock), lock=lock,
        Gen=methods.Gen, step=box.gen.step, func=methods.func,
        same=lambda x: x)


# A statement for each case.
STATEMENTS = {
    # An array type: sequence, mapping, and number slots, members, and
    # methods; a ufunc-like callable; a scalar type over float.
    "getitem": "a[3]", "setitem": "a[3] = 1.5", "getitem2": "a[1, 2]",
    "slice": "a[2:5]", "add": "a + b", "addc": "a + 1.0",
    "radd": "1.0 + a", "less": "a < b", "ufunc": "add(a, b)",
    "half": "half(a)", "sadd": "f + g", "saddc": "f + 1",
    "sless": "f < g", "sfloat": "float(f)", "item": "f.item()",
    "dtype": "a.dtype", "sdtype": "f.dtype", "shape": "a.shape",
    "len": "len(a)", "sum": "a.sum()", "max": "a.max()",
    "iterate": "for x in a: pass", "tolist": "a.tolist()",
    "array": "arrays.array(three)",
    "arrayliteral": "arrays.array([1.0, 2.0, 3.0])",
    "zeros": "arrays.zeros(10)", "zeroskw": "arrays.zeros(10, dtype=None)",
    "concat": "arrays.concat((a, b))", "reduce":
    "reduce(a, None, None, None, False, 1, True)", "pysum": "total(a)",
    "isinstance": "isinstance(a, ndarray)",
    "isinstance3": "isinstance(f, (int, float, ndarray))",
    "issubclass": "issubclass(ndarray, ndarray)",
    "shash": "hash(f)", "sbool": "not f", "method": "a.tolist",
    "getmissing": "getattr(a, 'nosuch', None)",
    "getmethod": "getattr(a, 'sum', None)", "hasmethod": "hasattr(a, 'sum')",
    "ndim": "len(a.shape)", "classattr": "ndarray.tolist",
    "shapeeq": "a.shape == (10,)", "through": "box.a.shape",
    "dtypeeq": "a.dtype == dtype", "star": "half(*args)",
    "dictkey": "lookup[f]", "unpack": "p, q = pair", "list": "list(a)",
    "mapfloat": "list(map(float, a))", "format": "f'{f}'",
    # Methods as Cython writes them, some that take a lock of Python's.
    "random": "gen.random()", "random3": "gen.random(3)",
    "randomkw": "gen.random(size=3)", "next": "gen.next()",
    "step": "gen.step(5)", "boxnext": "box.gen.next()", "bound": "step(5)",
    "subclass": "sub.next()", "twice": "sub.twice()",
    "locked": "gen.locked()", "rlocked": "slow.locked()",
    "calls": "gen.through(5)", "applypy": "gen.apply(same)",
    "applyfloat": "gen.apply(float)", "applymethod": "gen.apply(step)",
    "func": "func(2)", "funckw": "func(size=2)", "construct": "Gen(lock)",
    "mapstep": "for x in map(step, range(10)): pass",
}


def set_up_functions():
    """What the C functions of `functions` are called with."""

    class A:
        def __init__(self):
            self.alpha, self.beta = 1, 2

        def go(self):
            return 1

    def three():
        yield 1
        yield 2
        yield 3

    functions.setup(dict(
        k1="alpha", k2="beta", kmiss="missing", big=123456, f1=2.5,
        list_=[1000, 2000, 3000, 4000, 5000],
        dict_={"alpha": 1, "beta": 2, "c": 3}, tup=(5000,), inst=A(), cls=A,
        fn0=lambda: None, fn1=lambda a: a, fnkw=lambda **k: k, meth="go",
        str1="hello", str2="world", bytes1=b"hello world",
        set1={"alpha", 2}, gen=three))


def cases():
    """Each case's function of a count."""
    env = make_env()
    found = {}
    for name, statement in STATEMENTS.items():
        # (The loop's names are locals, as a program's would be.)
        args = ", ".join("%s=%s" % (k, k) for k in env)
        text = "def run(n, %s):\n    for _ in range(n):\n        %s\n" % (
            args, statement)
        scope = dict(env)
        exec(text, scope)
        found[name] = scope["run"]
    set_up_functions()
    # One C API function each, called in a loop in C.
    for name in dir(functions):
        if name.startswith("run_"):
            found["c_" + name[4:]] = getattr(functions, name)
    return found


def nanoseconds(run, n):
    """The least that one of a case's turns took, in five runs of `n`."""
    run(n)
    best = None
    for _ in range(5):
        start = time.perf_counter_ns()
        run(n)
        took = time.perf_counter_ns() - start
        best = took if best is None else min(best, took)
    return best / n


if __name__ == "__main__":
    all_cases = cases()
    if NAME == "list":
        print(" ".join(all_cases))
    elif NAME == "time":
        for name, run in all_cases.items():
            print(name, nanoseconds(run, N))
    else:
        for name in all_cases if NAME == "all" else [NAME]:
            all_cases[name](N)
