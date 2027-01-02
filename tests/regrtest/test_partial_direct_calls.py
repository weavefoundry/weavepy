"""A `functools.partial` over a Python function, a bound method or a class
calls its target with the stored arguments first, from a plain call and
from a spread one, whatever the target is (a leaf, a function with a loop
or a nested call, one with `*args`, defaults or keyword-only parameters),
and the partial, its arguments and the call's are released when CPython
releases them."""
import functools
import gc
import sys
import weakref

partial = functools.partial


def leaf(a, b):
    return a + b


def looped(a, b):
    t = 0
    for x in (a, b):
        t += x
    return t


def nested(a, b):
    return leaf(a, b) + len("ab")


def star(*a):
    return a


def defaults(a, b=10, c=100):
    return (a, b, c)


def kwonly(a, b, *, k=5):
    return (a, b, k)


def starkw(a, *rest, **kw):
    return (a, rest, sorted(kw.items()))


def raises(a, b):
    raise KeyError((a, b))


def frame_names(a, b):
    f = sys._getframe()
    return (f.f_code.co_name, f.f_back.f_code.co_name, a, b)


class Box:
    made = 0

    def __init__(self, a, b=2):
        Box.made += 1
        self.a = a
        self.b = b

    def m(self, a, b):
        return (self.a, a, b)

    def loop(self, a, b):
        t = self.a
        for x in (a, b):
            t += x
        return t

    @classmethod
    def cm(cls, a, b):
        return (cls.__name__, a, b)

    @staticmethod
    def sm(a, b):
        return ("static", a, b)

    def __call__(self, a, b):
        return ("called", self.a, a, b)


class Init:
    def __init__(self, a, b):
        self.total = 0
        for x in (a, b):
            self.total += x


class Slots:
    __slots__ = ("a", "b")

    def __init__(self, a, b):
        self.a = a
        self.b = b


def plain(i):
    box = Box(i)
    out = [
        P_LEAF(i),
        P_LOOPED(i),
        P_NESTED(i),
        P_STAR(i, i + 1),
        P_STAR(),
        P_DEFAULTS(),
        P_DEFAULTS(i),
        P_DEFAULTS(i, i),
        P_KWONLY(i),
        P_KWONLY(i, k=i),
        P_STARKW(i, x=i),
        P_FULL(),
        partial(box.m, 1)(i),
        partial(box.loop, 1)(i),
        P_CM(i),
        P_SM(i),
        partial(box, 1)(i),
        P_FRAMES(i),
    ]
    made = Box.made
    b = P_BOX(i)
    out.append((b.a, b.b, Box.made - made))
    b = P_BOX()
    out.append((b.a, b.b))
    out.append(P_INIT(i).total)
    s = P_SLOTS(i)
    out.append((s.a, s.b))
    return out


def spread(i):
    box = Box(i)
    one, two, none = (i,), (i, i + 1), ()
    out = [
        P_LEAF(*one),
        P_LOOPED(*one),
        P_NESTED(*one),
        P_STAR(*two),
        P_STAR(*none),
        P_DEFAULTS(*none),
        P_DEFAULTS(*two),
        P_KWONLY(*one),
        P_KWONLY(*one, **{"k": i}),
        P_STARKW(*two, **{"x": i}),
        P_FULL(*none),
        partial(box.m, 1)(*one),
        partial(box.loop, 1)(*one),
        P_CM(*one),
        P_SM(*one),
        P_FRAMES(*one),
        P_LEAF(*[i]),
    ]
    b = P_BOX(*one)
    out.append((b.a, b.b))
    out.append(P_INIT(*one).total)
    return out


def callbacks(i):
    out = []
    args = (i,)
    for cb in CALLBACKS:
        out.append(cb(*args))
    for cb in CALLBACKS:
        out.append(cb(i))
    return out


def errors(i):
    out = []
    for call in (
        lambda: P_LEAF(),
        lambda: P_LEAF(i, i),
        lambda: P_LOOPED(i, i, i),
        lambda: P_KWONLY(i, i),
        lambda: P_BOX(i, i),
        lambda: P_LEAF(*()),
        lambda: P_LOOPED(*(i, i)),
        lambda: P_SLOTS(),
    ):
        try:
            call()
        except TypeError:
            out.append("TypeError")
        else:
            out.append("no error")
    try:
        P_RAISES(i)
    except KeyError as e:
        out.append(e.args)
    try:
        P_RAISES(*(i,))
    except KeyError as e:
        out.append(e.args)
    return out


P_LEAF = partial(leaf, 1)
P_LOOPED = partial(looped, 1)
P_NESTED = partial(nested, 1)
P_STAR = partial(star, "s")
P_DEFAULTS = partial(defaults, "d")
P_KWONLY = partial(kwonly, 1)
P_STARKW = partial(starkw, 1)
P_FULL = partial(looped, 1, 2)
P_CM = partial(Box.cm, 1)
P_SM = partial(Box.sm, 1)
P_BOX = partial(Box, 7)
P_INIT = partial(Init, 1)
P_SLOTS = partial(Slots, 1)
P_RAISES = partial(raises, 1)
P_FRAMES = partial(frame_names, 1)
CALLBACKS = [P_LEAF, P_LOOPED, P_NESTED, P_STAR, partial(Box(3).m, 1), P_CM, P_SM, P_INIT, leaf.__get__(5)]

first = {}
for i in range(4000):
    got = (plain(i % 5), spread(i % 5), errors(i % 5))
    cb = callbacks(i % 5)
    cb[7] = cb[7].total
    cb[16] = cb[16].total
    got = got + (cb,)
    if i < 5:
        first[i] = got
    else:
        assert got == first[i % 5], (i, got, first[i % 5])

p = first[3][0]
assert p[:12] == [
    4, 4, 6, ("s", 3, 4), ("s",), ("d", 10, 100), ("d", 3, 100), ("d", 3, 3),
    (1, 3, 5), (1, 3, 3), (1, (3,), [("x", 3)]), 3,
], p[:12]
assert p[12:] == [
    (3, 1, 3), 7, ("Box", 1, 3), ("static", 1, 3), ("called", 3, 1, 3),
    ("frame_names", "plain", 1, 3), (7, 3, 1), (7, 2), 4, (1, 3),
], p[12:]
s = first[3][1]
assert s == [
    4, 4, 6, ("s", 3, 4), ("s",), ("d", 10, 100), ("d", 3, 4), (1, 3, 5), (1, 3, 3),
    (1, (3, 4), [("x", 3)]), 3, (3, 1, 3), 7, ("Box", 1, 3), ("static", 1, 3),
    ("frame_names", "spread", 1, 3), 4, (7, 3), 4,
], s
assert first[3][2] == ["TypeError"] * 8 + [((1, 3),), ((1, 3),)], first[3][2]
assert first[3][3] == [
    4, 4, 6, ("s", 3), (3, 1, 3), ("Box", 1, 3), ("static", 1, 3), 4, 8,
    4, 4, 6, ("s", 3), (3, 1, 3), ("Box", 1, 3), ("static", 1, 3), 4, 8,
], first[3][3]


# A partial only the call holds lives until its function returns, and its
# stored arguments with it.
class Tracked:
    alive = 0

    def __init__(self):
        Tracked.alive += 1

    def __del__(self):
        Tracked.alive -= 1


def alive_inside(t, b):
    for _ in (1,):
        pass
    return Tracked.alive


def temp_partial():
    return partial(alive_inside, Tracked())(1)


def temp_spread():
    return partial(alive_inside, Tracked())(*(1,))


def held_partial():
    p = partial(alive_inside, Tracked())
    inside = p(1)
    del p
    return inside, Tracked.alive


for i in range(3000):
    assert temp_partial() == 1, i
    assert Tracked.alive == 0, i
    assert temp_spread() == 1, i
    assert Tracked.alive == 0, i
    assert held_partial() == (1, 0), i


# A weak reference to a partial is cleared when the partial goes, not
# before its function ran.
def seen_inside(ref, x):
    for _ in (1,):
        pass
    return ref() is not None


for i in range(2000):
    p = partial(seen_inside)
    r = weakref.ref(p)
    q = partial(p, r)
    assert q(1) is True
    assert q(*(1,)) is True
    del p, q
    if i % 500 == 0:
        gc.collect()
    assert r() is None, i


# An argument the call holds the last reference to dies when the call is
# over.
def consume(a, t):
    for _ in (1,):
        pass
    return Tracked.alive


P_CONSUME = partial(consume, 1)
for i in range(3000):
    assert P_CONSUME(Tracked()) == 1
    assert Tracked.alive == 0
    assert P_CONSUME(*(Tracked(),)) == 1
    assert Tracked.alive == 0


# Rebinding what the partial calls is seen by the next call.
def one(a, b):
    for _ in (1,):
        pass
    return ("one", a, b)


def two(a, b):
    for _ in (1,):
        pass
    return ("two", a, b)


def call_it(p, x):
    return p(x)


def call_spread(p, args):
    return p(*args)


p1, p2 = partial(one, 1), partial(two, 2)
for i in range(3000):
    p = p1 if i % 3 else p2
    want = ("one", 1, i) if i % 3 else ("two", 2, i)
    assert call_it(p, i) == want
    assert call_spread(p, (i,)) == want


# Recursion through a partial ends in RecursionError.
def recurse(p, n):
    return p(p, n + 1)


P_REC = partial(recurse)
try:
    P_REC(P_REC, 0)
except RecursionError:
    pass
else:
    raise AssertionError("no RecursionError")

# A traced call still reports the function's call.
events = []


def tracer(frame, event, arg):
    if event == "call":
        events.append(frame.f_code.co_name)
    return None


sys.settrace(tracer)
try:
    P_LOOPED(2)
    P_LOOPED(*(2,))
finally:
    sys.settrace(None)
assert events == ["looped", "looped"], events
print("ok")
