"""An exception class with a Python `__init__` built with keywords, or
from a spread tuple and mapping, has `BaseException.__new__`'s `args` (the
positional arguments alone) before `__init__` runs, whatever `__init__`
then does with them; a builtin exception class built from a spread tuple
is the one a plain call builds."""
import gc
import pickle


class Coded(Exception):
    def __init__(self, msg, code=0):
        super().__init__(msg)
        self.code = code


class KwOnly(Exception):
    def __init__(self, msg, *, code=0):
        super().__init__(msg)
        self.code = code


class Naive(Exception):
    """Never calls the base `__init__`: `args` stay as seeded."""

    def __init__(self, msg, code=0, extra=None):
        self.seen = self.args
        self.msg = msg
        self.code = code


class Rewrites(Exception):
    def __init__(self, msg, code=0):
        self.before = self.args
        super().__init__("%s (%d)" % (msg, code))
        self.code = code


class Collects(Exception):
    def __init__(self, *args, **kw):
        self.before = self.args
        super().__init__(*args)
        self.kw = kw


class Child(Coded):
    def __init__(self, msg, detail=None):
        super().__init__(msg, code=7)
        self.detail = detail


class Slotted(Exception):
    __slots__ = ("code",)

    def __init__(self, msg, code=0):
        super().__init__(msg)
        self.code = code


class Lookup(KeyError):
    def __init__(self, key, where=None):
        super().__init__(key)
        self.where = where


class Stop(StopIteration):
    def __init__(self, value, tag=None):
        super().__init__(value)
        self.tag = tag


def build_all(i):
    out = []
    e = Coded("m%d" % i, code=i)
    out.append((type(e).__name__, e.args, e.code, str(e)))
    e = Coded(msg="k%d" % i, code=i)
    out.append((type(e).__name__, e.args, e.code, str(e)))
    e = KwOnly("m", code=i)
    out.append((type(e).__name__, e.args, e.code))
    e = Naive("m", code=i)
    out.append((e.seen, e.args, e.msg, e.code))
    e = Naive("m", i, extra=[i])
    out.append((e.seen, e.args, e.msg, e.code))
    e = Naive(msg="m", code=i)
    out.append((e.seen, e.args, e.msg, e.code))
    e = Rewrites("m", code=i)
    out.append((e.before, e.args, e.code, str(e)))
    e = Collects("a", i, flag=True)
    out.append((e.before, e.args, e.kw))
    e = Child("c", detail=i)
    out.append((e.args, e.code, e.detail))
    e = Slotted("s", code=i)
    out.append((e.args, e.code))
    e = Lookup("k", where=i)
    out.append((e.args, e.where, str(e)))
    e = Stop(i, tag="t")
    out.append((e.args, e.value, e.tag))
    return out


def spread_all(i):
    out = []
    a, k = ("m",), {"code": i}
    e = Coded(*a, **k)
    out.append((e.args, e.code))
    e = Naive(*a, **k)
    out.append((e.seen, e.args, e.code))
    e = Naive(*("m", i), **{"extra": 1})
    out.append((e.seen, e.args, e.code))
    e = Collects(*("a", i), **{"flag": True})
    out.append((e.before, e.args, e.kw))
    e = Collects(*(), **{"only": i})
    out.append((e.before, e.args, e.kw))
    for cls in (ValueError, KeyError, RuntimeError, StopIteration, OSError, AttributeError):
        t = ("x", i)
        e = cls(*t)
        f = cls("x", i)
        out.append((type(e) is type(f), e.args == f.args, str(e) == str(f), repr(e) == repr(f)))
        e = cls(*[])
        out.append((type(e).__name__, e.args, str(e)))
    e = StopIteration(*(i,))
    out.append(e.value)
    e = OSError(*(2, "gone"))
    out.append((type(e).__name__, e.errno, e.strerror))
    e = ExceptionGroup(*("g", [ValueError(i)]))
    out.append((type(e).__name__, e.message, len(e.exceptions)))
    return out


def raised(i):
    try:
        raise Coded("r", code=i)
    except Coded as e:
        first = (e.args, e.code, e.__traceback__ is not None)
    try:
        raise Naive("r", code=i)
    except Exception as e:
        second = (type(e).__name__, e.args, e.seen, e.code)
    try:
        raise Child("r", detail=i)
    except Coded as e:
        third = (e.args, e.code, e.detail)
    return first, second, third


def errors(i):
    out = []
    for call in (
        lambda: Coded(code=i),
        lambda: Coded("m", code=i, other=1),
        lambda: Coded("m", i, code=i),
        lambda: KwOnly("m", i),
        lambda: Coded(*("m",), **{"nope": 1}),
        lambda: ValueError(*("m",), **{"nope": 1}),
    ):
        try:
            call()
        except TypeError as e:
            out.append(type(e).__name__)
        else:
            out.append("no error")
    return out


expect = None
for i in range(4000):
    got = (build_all(i % 5), spread_all(i % 5), raised(i % 5), errors(i % 5))
    if i < 5:
        if i == 0:
            first = {}
        first[i] = got
    else:
        assert got == first[i % 5], (i, got, first[i % 5])

b = first[3][0]
assert b[0] == ("Coded", ("m3",), 3, "m3"), b[0]
assert b[1] == ("Coded", ("k3",), 3, "k3"), b[1]
assert b[2] == ("KwOnly", ("m",), 3), b[2]
assert b[3] == (("m",), ("m",), "m", 3), b[3]
assert b[4] == (("m", 3), ("m", 3), "m", 3), b[4]
assert b[5] == ((), (), "m", 3), b[5]
assert b[6] == (("m",), ("m (3)",), 3, "m (3)"), b[6]
assert b[7] == (("a", 3), ("a", 3), {"flag": True}), b[7]
assert b[8] == (("c",), 7, 3), b[8]
assert b[9] == (("s",), 3), b[9]
assert b[10] == (("k",), 3, "'k'"), b[10]
assert b[11] == ((3,), 3, "t"), b[11]
s = first[3][1]
assert s[0] == (("m",), 3), s[0]
assert s[1] == (("m",), ("m",), 3), s[1]
assert s[2] == (("m", 3), ("m", 3), 3), s[2]
assert s[3] == (("a", 3), ("a", 3), {"flag": True}), s[3]
assert s[4] == ((), (), {"only": 3}), s[4]
assert all(row == (True, True, True, True) for row in s[5:17:2]), s[5:17]
assert s[-3] == 3 and s[-2] == ("FileNotFoundError", 2, "gone"), s[-3:]
assert s[-1] == ("ExceptionGroup", "g", 1), s[-1]
assert first[3][2] == (
    (("r",), 3, True),
    ("Naive", ("r",), ("r",), 3),
    (("r",), 7, 3),
), first[3][2]
assert first[3][3] == ["TypeError"] * 6, first[3][3]


# An instance in the arguments keeps the exception collectable and alive
# as long as the exception is.
class Payload:
    alive = 0

    def __init__(self):
        Payload.alive += 1

    def __del__(self):
        Payload.alive -= 1


def holds():
    e = Naive(Payload(), code=1)
    assert Payload.alive == 1
    return e


for i in range(2000):
    e = holds()
    assert Payload.alive == 1, Payload.alive
    assert isinstance(e.args[0], Payload) and e.msg is e.args[0]
    del e
    assert Payload.alive == 0, Payload.alive


# A cycle through the arguments is collected.
def cyclic():
    box = []
    e = Naive(box, code=2)
    box.append(e)


for i in range(200):
    cyclic()
gc.collect()

# Pickling goes by `args` and the instance's attributes.
e = pickle.loads(pickle.dumps(Naive("p", code=4)))
assert e.args == ("p",) and e.msg == "p" and e.code == 4, (e.args, e.msg, e.code)
print("ok")
