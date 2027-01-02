"""Instructions whose operands compiled code has no lane for run in place.

Each function below runs often enough to be compiled, with an operand that
only the general handler takes: a subclass of a built-in type, a key whose
hash is Python's, an attribute behind a descriptor, a deletion that runs
code. The answers, the errors, the lines in the tracebacks, and what the
called code sees of its caller are the ones that the interpreter gives.
"""

import sys
import threading

N = 300
log = []


class Text(str):
    __slots__ = ()


class Table(dict):
    def __missing__(self, key):
        log.append(key)
        return "<%s>" % key


class Key:
    def __init__(self, n):
        self.n = n

    def __hash__(self):
        if self.n < 0:
            raise ValueError("no hash")
        return hash(self.n)

    def __eq__(self, other):
        return isinstance(other, Key) and self.n == other.n


def format_table(s, table):
    x = [s]
    text = s % table
    return text, x


def check_percent():
    s = Text("%(a)s-%(b)s")
    for i in range(N):
        assert format_table(s, Table(a=i)) == ("%d-<b>" % i, [s])
    assert log == ["b"] * N
    del log[:]
    for i in range(N):
        assert format_table(Text("%(a)s"), {"a": Text("x")})[0] == "x"
        try:
            format_table(Text("%(a)s %(q)s"), {"a": 1})
        except KeyError as e:
            assert e.args == ("q",)
            assert e.__traceback__.tb_next.tb_lineno == line_of(format_table, 2)
        else:
            raise AssertionError("no KeyError")


def line_of(f, k):
    return f.__code__.co_firstlineno + k


class Bits:
    def __init__(self, names):
        self.names = names

    def __ror__(self, other):
        return ("ror", other, self.names)


def merge(have, more):
    have |= more
    return have


def check_in_place_or():
    for i in range(N):
        assert merge(frozenset("a"), {"b"}) == frozenset("ab")
        assert type(merge(frozenset("a"), {"b"})) is frozenset
        assert merge(1, Bits(i)) == ("ror", 1, i)
        assert merge({"a": 1}, Table(b=i)) == {"a": 1, "b": i}
        try:
            merge(frozenset(), [1])
        except TypeError as e:
            assert "|=" in str(e), e
        else:
            raise AssertionError("no TypeError")


def spread(a, b):
    first = len(a)
    d = {**a, "mid": first, **b}
    return d


class Odd:
    """A mapping by its methods alone."""

    def __init__(self, fail=False):
        self.fail = fail

    def keys(self):
        log.append(sys._getframe(1).f_code.co_name)
        return ["k1", "k2"]

    def __getitem__(self, key):
        if self.fail and key == "k2":
            raise LookupError(key)
        return key.upper()


def check_spread():
    del log[:]
    for i in range(N):
        assert spread(Table(x=i), {"y": 1}) == {"x": i, "mid": 1, "y": 1}
        assert list(spread(Table(y=i), {"y": 1})) == ["y", "mid"]
    a = {"a": 1}
    for i in range(N):
        assert spread(a, Odd()) == {"a": 1, "mid": 1, "k1": "K1", "k2": "K2"}
        try:
            spread(a, Odd(True))
        except LookupError as e:
            assert e.args == ("k2",)
            assert e.__traceback__.tb_next.tb_lineno == line_of(spread, 2)
        else:
            raise AssertionError("no LookupError")
        try:
            spread(a, 5)
        except TypeError as e:
            assert "mapping" in str(e)
        else:
            raise AssertionError("no TypeError")
    assert set(log) == {"spread"}, set(log)
    del log[:]


def by_key(keys, i):
    return {k: i for k in keys}


def key_set(keys):
    return {k for k in keys}


def check_comprehensions():
    names = [Text("a"), Text("b"), Text("a")]
    keys = [Key(1), Key(2), Key(1)]
    for i in range(N):
        assert by_key(names, i) == {"a": i, "b": i}
        assert [k.n for k in by_key(keys, i)] == [1, 2]
        assert next(iter(by_key(keys, i))) is keys[0]
        assert key_set(names) == {"a", "b"}
        assert len(key_set(keys)) == 2
        for f in (lambda: by_key([Key(1), Key(-1)], 0),
                  lambda: key_set([Key(1), Key(-1)])):
            try:
                f()
            except ValueError as e:
                assert e.args == ("no hash",)
            else:
                raise AssertionError("no ValueError")


class Dropped:
    def __init__(self, note):
        self.note = note

    def __del__(self):
        log.append(self.note)


class Slots:
    __slots__ = ("a", "b", "__dict__", "__weakref__")


class Guarded:
    def __init__(self):
        self.x = 1

    def __delattr__(self, name):
        log.append((name, sys._getframe(1).f_code.co_name))
        object.__delattr__(self, name)


def drop_a(o, tail):
    before = len(log)
    del o.a
    return len(log) - before, tail


def drop_x(o):
    del o.x
    return o


def check_delete():
    del log[:]
    for i in range(N):
        s = Slots()
        s.a = Dropped(i)
        assert drop_a(s, i) == (1, i)
        assert log.pop() == i
        try:
            drop_a(s, i)
        except AttributeError as e:
            assert str(e) == "a", e
        else:
            raise AssertionError("no AttributeError")
        s.c = 1
        g = drop_x(Guarded())
        assert not hasattr(g, "x")
        assert log.pop() == ("x", "drop_x")
    assert log == []


class Plain:
    kind = "plain"

    def __init__(self):
        self.a = 1

    def show(self):
        return self.a


def clone(o, extra):
    new = o.__class__.__new__(o.__class__)
    new.__dict__ = {**o.__dict__, "extra": extra}
    return new


def set_dict(o, d):
    x = [o]
    o.__dict__ = d
    return x


def check_dict_store():
    p = Plain()
    for i in range(N):
        q = clone(p, i)
        assert type(q) is Plain and q.show() == 1 and q.extra == i
        d = {"a": i}
        assert set_dict(q, d)[0] is q
        assert q.show() == i
        q.z = 5
        assert d["z"] == 5
        d["a"] = "new"
        assert q.show() == "new"
        try:
            set_dict(q, 3)
        except TypeError:
            pass
        else:
            raise AssertionError("no TypeError")


class Meta(type):
    def __setattr__(cls, name, value):
        log.append(name)
        super().__setattr__(name, value)


class Settable(metaclass=Meta):
    level = 0


def set_level(cls, value):
    cls.level = value
    return cls.level


def check_class_store():
    del log[:]
    for i in range(N):
        assert set_level(Settable, i) == i
        assert set_level(Plain, i) == i
    assert log == ["level"] * N
    del log[:]


local = threading.local()


def read_local():
    return local.value, local.call()


def check_thread_local():
    local.value = 5
    local.call = lambda: "called"
    for i in range(N):
        assert read_local() == (5, "called")
    seen = []

    def run():
        for i in range(N):
            try:
                read_local()
            except AttributeError as e:
                seen.append(str(e))
        local.value = 6
        local.call = lambda: "other"
        seen.append(read_local())

    t = threading.Thread(target=run)
    t.start()
    t.join()
    assert len(seen) == N + 1 and seen[-1] == (6, "other")
    assert "value" in seen[0]
    assert read_local() == (5, "called")


def lookup(d, k):
    return [d[k], k]


def put(d, k, v):
    d[k] = v
    return d


def remove(d, k):
    del d[k]
    return d


def check_subscripts():
    d = {Key(1): "one", Key(2): "two"}
    k = Key(1)
    for i in range(N):
        assert lookup(d, k)[0] == "one"
        assert lookup(d, Key(2))[0] == "two"
        assert put({}, k, i)[Key(1)] == i
        assert remove({Key(1): 1, 2: 3}, k) == {2: 3}
        for f in (lambda: lookup(d, Key(-1)), lambda: put({}, Key(-1), 1),
                  lambda: remove({1: 1}, Key(-1))):
            try:
                f()
            except ValueError as e:
                assert e.args == ("no hash",)
            else:
                raise AssertionError("no ValueError")
        try:
            lookup(d, Key(9))
        except KeyError as e:
            assert e.args[0].n == 9


def in_generator(rows, table):
    for row in rows:
        try:
            yield Text("%(k)s") % {**table, "k": row}
        except LookupError:
            yield "lost"


def check_generator():
    for i in range(N):
        assert list(in_generator([1, 2], Odd())) == ["1", "2"]
        assert list(in_generator([1, 2], Odd(True))) == ["lost", "lost"]
    del log[:]


class Tracing:
    """A mapping whose reading starts a trace function."""

    def __init__(self, events):
        self.events = events

    def keys(self):
        def trace(frame, event, arg):
            self.events.append((frame.f_code.co_name, event))
            return trace
        sys.settrace(trace)
        return ["k"]

    def __getitem__(self, key):
        return 1


def after(d):
    return d


def traced(m):
    d = {**m}
    after(d)
    return d


def check_trace_started_inside():
    m = Tracing([])
    for i in range(N):
        m.events = []
        assert traced(m) == {"k": 1}
        sys.settrace(None)
        names = [name for name, event in m.events if event == "call"]
        assert "after" in names, m.events


class Holder:
    pass


class Heir(Holder):
    @property
    def same(self):
        return complex(3, 4)


def check_values_seldom_kept_on_a_class():
    import types

    def made(k):
        """Fresh objects of types that no access binds."""
        return [
            iter([k, k + 1]),
            map(abs, [-k]),
            (k + i for i in range(2)),
            range(k, k + 3),
            slice(k, k + 1),
            Key(k).__hash__,
            [k].append,
            bytearray(b"x" * (k + 1)),
            types.MappingProxyType({"k": k}),
            {k: k}.items(),
            complex(k, 1),
            made.__code__,
            1 << (70 + k),
        ]

    def through_the_instance(o, n):
        for _ in range(n):
            value = o.kept
        return value

    def through_the_class(cls, n):
        for _ in range(n):
            value = cls.kept
        return value

    def through_a_field(o, n):
        for _ in range(n):
            value = o.inner.kept
        return value

    heir, outer = Heir(), Holder()
    outer.inner = heir
    for k in range(4):
        for i in range(len(made(k))):
            # (The class's reference is the only one that lasts.)
            Holder.kept = made(k)[i]
            for _ in range(3):
                value = through_the_instance(heir, N)
                assert value is Holder.__dict__["kept"], (k, i)
                assert through_the_class(Heir, N) is value
                assert through_a_field(outer, N) is value
            del value
            # The instance's own value wins, and goes again.
            heir.kept = "own"
            assert through_the_instance(heir, 3) == "own"
            assert through_a_field(outer, 3) == "own"
            del heir.kept
            assert through_the_instance(heir, 3) is Holder.__dict__["kept"]
    del Holder.kept
    for read in (
        lambda: through_the_instance(heir, 1),
        lambda: through_the_class(Heir, 1),
    ):
        try:
            read()
        except AttributeError as e:
            assert "kept" in str(e)
        else:
            raise AssertionError("no AttributeError")


def check_an_iterator_kept_on_a_class():
    # An iterator on the class goes on where the last read left it.
    Holder.numbers = iter(range(10**6))

    def steps(o, n):
        for _ in range(n):
            last = next(o.numbers)
        return last

    assert steps(Heir(), N) == N - 1
    assert steps(Holder(), N) == 2 * N - 1
    assert steps(Heir, N) == 3 * N - 1
    heir = Heir()
    for _ in range(N):
        assert heir.same == 3 + 4j


for check in list(globals().values()):
    if callable(check) and getattr(check, "__name__", "").startswith("check_"):
        check()
print("ok")
