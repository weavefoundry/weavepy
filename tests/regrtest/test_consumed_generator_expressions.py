"""Generator expressions handed straight to a consumer, run in hot loops:
values, order, errors, early ends, and what is alive when."""

import gc
import sys
import weakref

ROUNDS = 3000


def check(got, want):
    if got != want:
        raise AssertionError("got %r, want %r" % (got, want))


# --- each consumer, over several sources -------------------------------


def consumers(xs, k):
    a = set(x + k for x in xs)
    b = frozenset(x * 2 for x in xs if x)
    c = dict((x, k) for x in xs)
    d = sum(x * k for x in xs)
    e = sum((x for x in xs), 10)
    f = min(x - k for x in xs)
    g = max((x - k for x in xs), default=None)
    h = sorted(-x for x in xs)
    i = list(x + 1 for x in xs)
    j = tuple(x + 2 for x in xs)
    m = any(x == k for x in xs)
    n = all(x != k for x in xs)
    o = ",".join(str(x) for x in xs)
    return a, b, c, d, e, f, g, h, i, j, m, n, o


def test_consumers():
    xs = [3, 1, 0, 2]
    want = (
        {5, 3, 2, 4},
        frozenset({6, 2, 4}),
        {3: 2, 1: 2, 0: 2, 2: 2},
        12,
        16,
        -2,
        1,
        [-3, -2, -1, 0],
        [4, 2, 1, 3],
        (5, 3, 2, 4),
        True,
        False,
        "3,1,0,2",
    )
    for r in range(ROUNDS):
        check(consumers(xs, 2), want)
    for source in ((3, 1, 0, 2), {3: 1, 1: 1, 0: 1, 2: 1}, iter([3, 1, 0, 2])):
        check(set(x + 2 for x in source), want[0])


def sources(n):
    out = []
    out.append(list(x for x in range(n)))
    out.append(list(k for k in {"a": 1, "b": 2}))
    out.append(list((k, v) for k, v in {"a": 1, "b": 2}.items()))
    out.append(list((i, c) for i, c in enumerate("abc")))
    out.append(list((a, b) for a, b in zip([1, 2], "xy")))
    out.append(list(a * b for a in range(3) for b in range(a)))
    out.append(sum(1 for line in ["a", "", "b"] if line))
    out.append(list(row[0] for row in [[1, 2], [3, 4]]))
    return out


def test_sources():
    want = [
        [0, 1, 2, 3],
        ["a", "b"],
        [("a", 1), ("b", 2)],
        [(0, "a"), (1, "b"), (2, "c")],
        [(1, "x"), (2, "y")],
        [0, 0, 2],
        2,
        [1, 3],
    ]
    for r in range(ROUNDS):
        check(sources(4), want)


# --- cells, globals, rebinding -----------------------------------------

SCALE = 3


def cells(xs):
    k = 1
    total = 0
    for step in range(3):
        k += step
        total += sum(x * k * SCALE for x in xs)
        total += len(set((x, k) for x in xs))
    return total


def test_cells():
    global SCALE
    for r in range(ROUNDS):
        check(cells([1, 2, 3]), 3 * 6 * (1 + 2 + 4) + 9)
    SCALE = 5
    check(cells([1, 2, 3]), 5 * 6 * (1 + 2 + 4) + 9)
    SCALE = 3


def outer(k):
    def inner(xs):
        return any(x > k for x in xs), [sum(x + k for x in xs)]

    return inner


def test_free_variables():
    f, g = outer(2), outer(10)
    for r in range(ROUNDS):
        check(f([1, 2, 3]), (True, [12]))
        check(g([1, 2, 3]), (False, [36]))


def iterable_first(k, log):
    # The first iterable runs before the consumer takes anything.
    def source():
        log.append("source")
        return [k, k + 1]

    return set(x + k for x in source())


def test_iterable_first():
    for r in range(ROUNDS):
        log = []
        check(iterable_first(1, log), {2, 3})
        check(log, ["source"])


def nested_iterable(rows):
    return sum(x for x in [sum(y for y in row) for row in rows])


def test_nested_iterable():
    for r in range(ROUNDS):
        check(nested_iterable([[1, 2], [3], []]), 6)


# --- errors --------------------------------------------------------------


def divide(xs, k):
    return set(k // x for x in xs)


def lookup(d, ks):
    return list(d[k] for k in ks)


def test_errors():
    for r in range(ROUNDS):
        check(divide([1, 2], 4), {4, 2})
        check(lookup({"a": 1}, ["a", "a"]), [1, 1])
    for r in range(200):
        try:
            divide([1, 0, 2], 4)
        except ZeroDivisionError as e:
            tb = e.__traceback__
            names = []
            while tb is not None:
                names.append(tb.tb_frame.f_code.co_name)
                tb = tb.tb_next
            check(names, ["test_errors", "divide", "<genexpr>"])
        else:
            raise AssertionError("no error")
        try:
            lookup({"a": 1}, ["a", "b"])
        except KeyError as e:
            check(e.args, ("b",))
            check(e.__traceback__.tb_next.tb_next.tb_frame.f_code.co_name, "<genexpr>")
        else:
            raise AssertionError("no error")


def hashes(xs):
    return set(x for x in xs)


def adds(xs):
    return sum(x for x in xs)


def lows(xs):
    return min(x for x in xs)


def test_refused_values():
    for r in range(ROUNDS):
        check(hashes([1, 2]), {1, 2})
        check(adds([1, 2.5]), 3.5)
        check(lows([2, 1]), 1)
    for f, bad in ((hashes, [1, [], 2, 3]), (adds, [1, "a", 2, 3])):
        for r in range(100):
            it = iter(bad)
            try:
                f(it)
            except TypeError:
                # Taken up to the value that failed, and no further.
                check(list(it), [2, 3])
            else:
                raise AssertionError("no error")
    for r in range(100):
        try:
            lows([])
        except ValueError:
            pass
        else:
            raise AssertionError("no error")
        try:
            lows(["a", 1])
        except TypeError:
            pass
        else:
            raise AssertionError("no error")


# --- Python methods seen in the order they'd run -------------------------


class Item:
    log = None

    def __init__(self, v):
        self.v = v

    def __hash__(self):
        if Item.log is not None:
            Item.log.append(("hash", self.v))
        return self.v

    def __eq__(self, other):
        return self.v == other.v

    def __bool__(self):
        if Item.log is not None:
            Item.log.append(("bool", self.v))
        return self.v > 0

    def __add__(self, other):
        Item.log.append(("add", self.v))
        return self.v + other

    __radd__ = __add__


def watched(xs):
    for x in xs:
        if Item.log is not None:
            Item.log.append(("next", getattr(x, "v", x)))
        yield x


def test_order():
    for r in range(ROUNDS):
        check(hashes(watched([1, 2])), {1, 2})
        check(adds(watched([1, 2])), 3)
        check(any(x for x in watched([0, 1])), True)
    for r in range(100):
        Item.log = []
        hashes(watched([Item(1), Item(2)]))
        check(Item.log, [("next", 1), ("hash", 1), ("next", 2), ("hash", 2)])
        Item.log = []
        check(any(x for x in watched([Item(0), Item(1), Item(2)])), True)
        check(Item.log, [("next", 0), ("bool", 0), ("next", 1), ("bool", 1)])
        Item.log = []
        check(adds(watched([Item(1), Item(2)])), 3)
        check(Item.log, [("next", 1), ("add", 1), ("next", 2), ("add", 2)])
        Item.log = None


# --- early ends and lifetimes ----------------------------------------------


class Dies:
    count = 0

    def __init__(self, v):
        self.v = v

    def __del__(self):
        Dies.count += 1


def first_big(items, k):
    return any(d.v > k for d in items)


def fresh(n):
    return [Dies(i) for i in range(n)]


def test_lifetimes():
    keep = fresh(4)
    for r in range(ROUNDS):
        check(first_big(keep, 1), True)
        check(first_big(keep, 9), False)
    check(sys.getrefcount(keep[2]) <= 3, True)
    Dies.count = 0
    for r in range(100):
        check(first_big(fresh(4), 1), True)
        check(Dies.count, 4 * (r + 1))
    Dies.count = 0
    for r in range(100):
        check(len(list(d for d in fresh(3))), 3)
        check(Dies.count, 3 * (r + 1))
    ref = weakref.ref(keep[1])
    del keep
    check(ref(), None)


def shared_iterator(n):
    it = iter(range(n))
    found = any(x == 3 for x in it)
    return found, list(it)


def test_early_end_leaves_the_rest():
    for r in range(ROUNDS):
        check(shared_iterator(6), (True, [4, 5]))
        check(shared_iterator(3), (False, []))


def changing(xs, stop):
    return list(xs.append(x) or x for x in xs if len(xs) < stop)


def test_source_changed_by_the_body():
    for r in range(ROUNDS):
        check(changing([1, 2], 6), [1, 2, 1, 2])
    d = {1: 1, 2: 2}
    for r in range(100):
        try:
            list(d.pop(k) for k in d)
        except RuntimeError:
            d = {1: 1, 2: 2}
        else:
            raise AssertionError("no error")


# --- consumers replaced ------------------------------------------------


def by_name(xs):
    return set(x for x in xs), any(x for x in xs), sum(x for x in xs)


def test_replaced_consumers():
    for r in range(ROUNDS):
        check(by_name([0, 1]), ({0, 1}, True, 1))
    seen = []

    def fake(gen):
        seen.append(type(gen).__name__)
        return list(gen)

    g = globals()
    g["set"] = g["any"] = g["sum"] = fake
    try:
        for r in range(50):
            check(by_name([0, 1]), ([0, 1], [0, 1], [0, 1]))
    finally:
        del g["set"], g["any"], g["sum"]
    check(set(seen), {"generator"})
    check(by_name([0, 1]), ({0, 1}, True, 1))


# --- many values, observers, collections -------------------------------


def test_many():
    n = 70000
    for r in range(4):
        check(len(set(x for x in range(n))), n)
        check(sum(x for x in range(n)), n * (n - 1) // 2)
        check(max(x for x in range(n)), n - 1)
        check(len(dict((x, x) for x in range(n))), n)


def test_traced():
    calls = []

    def trace(frame, event, arg):
        if event == "call":
            calls.append(frame.f_code.co_name)
        return None

    for r in range(ROUNDS):
        divide([1, 2], 4)
    sys.settrace(trace)
    try:
        divide([1, 2], 4)
    finally:
        sys.settrace(None)
    # (One call event for each resume of the generator.)
    check(calls, ["divide", "<genexpr>", "<genexpr>", "<genexpr>"])


def test_collected():
    for r in range(300):
        xs = [[i] for i in range(20)]
        check(sum(x[0] for x in xs), 190)
        if r % 50 == 0:
            gc.collect()


def recursive(n):
    if n == 0:
        return 1
    return sum(recursive(n - 1) for _ in range(2))


def deep(n):
    return any(x for x in [n]) and deep(n - 1)


def test_recursion():
    for r in range(50):
        check(recursive(5), 32)
    for r in range(200):
        check(deep(20), False)


# --- inside a generator ------------------------------------------------


def rows(n):
    pool = tuple(range(n))
    for i in range(n):
        yield (
            tuple(pool[j] + i for j in pool),
            len(set(j % 2 for j in pool)),
            any(j == i for j in pool),
            sum(j for j in pool if j != i),
        )


def quotients(xs, n):
    for i in range(n, -1, -1):
        try:
            yield list(x // i for x in xs)
        except ZeroDivisionError as e:
            yield type(e).__name__


def asks():
    # The generator stops between an expression's start and its call.
    total = 0
    while True:
        k = total
        total = sum(x + k for x in (yield total))


def nested(xss):
    return list(tuple(x + len(xs) for x in xs) for xs in xss)


def escapes(xs):
    for x in xs:
        yield set(y for y in xs if y != x)


def test_inside_a_generator():
    want = [
        ((0, 1, 2), 2, True, 3),
        ((1, 2, 3), 2, True, 2),
        ((2, 3, 4), 2, True, 1),
    ]
    for r in range(ROUNDS):
        check(list(rows(3)), want)
        check(list(quotients([4, 2], 2)), [[2, 1], [4, 2], "ZeroDivisionError"])
        check(nested([[1], [2, 3]]), [(2,), (4, 5)])
        for got in rows(2):
            pass
        check(got, ((1, 2), 2, True, 0))
        check([len(s) for s in escapes("abc")], [2, 2, 2])
    g = asks()
    check(next(g), 0)
    for r in range(ROUNDS):
        g.send([])
        check(g.send([1, 2]), 3)
        check(g.send((1,)), 4)
    try:
        g.send(["x"])
    except TypeError:
        pass
    else:
        raise AssertionError("no error")
    check(list(g), [])


for name, test in sorted(globals().copy().items()):
    if name.startswith("test_"):
        test()
print("ok")
