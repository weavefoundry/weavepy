"""Functions that return early after a test or two, called from hot code.

The tests may run in the caller's compiled code and the rest of the call in
the function's own, from the block the tests got to: locals, defaults,
closures, tracebacks, frames and lifetimes have to come out as one call's.
"""

import copy
import sys
import unittest
import weakref

ROUNDS = 3000
DONE = frozenset(range(0, 100, 2))


def long_rest(x, log):
    # Enough of a body that the function never runs in line whole.
    total = 0
    for k in range(3):
        total += k * x
    if total > 10 ** 9:
        log.append("huge")
    if total < -(10 ** 9):
        log.append("tiny")
    parts = [x, total]
    parts.append(len(parts))
    text = "%s-%s-%s" % (parts[0], parts[1], parts[2])
    try:
        value = int(text.split("-")[0])
    except ValueError:
        value = None
    pair = {"a": value, "b": total}
    pair["c"] = pair["a"]
    return pair["b"] + (pair["c"] or 0)


def visit(x, log, step=1, *, scale=2):
    if x in DONE:
        return x
    seen = x + step
    log.append(seen)
    if log is None:
        raise AssertionError
    return long_rest(seen, log) * scale


def rebinds(x, y=None):
    kind = type(x)
    if kind is str:
        return kind
    if y is None:
        y = []
    x = [x, kind]
    y.extend(x)
    for item in y:
        x = item
    out = {}
    out["x"] = x
    out["y"] = y
    out["n"] = len(y)
    if out["n"] > 100:
        out.clear()
    return out


def fails(x):
    if x > 0:
        return x
    a = x - 1
    b = a * 2
    names = {"a": a, "b": b}
    names.update(c=a + b)
    try:
        names["d"] = [1, 2, 3][x]
    except IndexError:
        names["d"] = None
    if names["d"] is None:
        raise ValueError("bad", x, sorted(names))
    return names["d"]


def frames(flag):
    if flag:
        return None
    here = sys._getframe()
    names = []
    while here is not None and len(names) < 3:
        names.append((here.f_code.co_name, dict(here.f_locals).get("flag")))
        here = here.f_back
    names.append(len(names))
    if len(names) > 50:
        names.clear()
    for _ in range(2):
        names.append(_)
    return names


class Node:
    def __init__(self, value, kids=()):
        self.value = value
        self.kids = list(kids)
        self.hits = 0

    def walk(self, depth, out):
        if depth == 0:
            return self.value
        self.hits += 1
        out.append(self.value)
        total = self.value
        for kid in self.kids:
            total += kid.walk(depth - 1, out)
        if total > 10 ** 12:
            out.clear()
            total = 0
        if self.hits > 10 ** 9:
            raise OverflowError
        return total


def closure(limit):
    def inner(x, log):
        if x < limit:
            return -x
        log.append((x, limit))
        return long_rest(x, log) + limit
    return inner


def spread(values, s, d):
    # `values` and `d2` are shared with the generator expression.
    if d not in values[s]:
        return values
    values[s] = values[s].replace(d, "")
    if len(values[s]) == 0:
        return False
    if len(values[s]) == 1:
        d2 = values[s]
        if not all(spread(values, k, d2) for k in range(len(values))
                   if k != s):
            return False
    return values


def shares(x, limit):
    if x < limit:
        return x

    def grow():
        nonlocal x
        x += limit
        return x
    grow()
    return grow, lambda: (x, limit)


class Tracked:
    pass


def keeps(obj, flag):
    if flag:
        return None
    ref = weakref.ref(obj)
    obj = None
    parts = []
    for k in range(3):
        parts.append(k)
    if len(parts) > 10:
        parts.clear()
    parts.append(ref)
    parts.reverse()
    return parts[0]


class EarlyReturns(unittest.TestCase):
    def test_both_ways(self):
        want_log, log = [], []
        got = []
        for i in range(ROUNDS):
            got.append(visit(i % 100, log))
        for i in range(ROUNDS):
            x = i % 100
            if x % 2 == 0:
                self.assertEqual(got[i], x)
            else:
                want_log.append(x + 1)
                # 3 * (x + 1) from the loop, and x + 1 again.
                self.assertEqual(got[i], 4 * (x + 1) * 2)
        self.assertEqual(log, want_log)

    def test_defaults_and_keywords(self):
        log = []
        total = 0
        for i in range(ROUNDS):
            total += visit(i % 7, log, 2)
            total += visit(i % 7, log, scale=3)
            total += visit(i % 7, log, step=5, scale=1)
        want = 0
        for i in range(ROUNDS):
            x = i % 7
            if x % 2 == 0:
                want += 3 * x
            else:
                want += 4 * (x + 2) * 2 + 4 * (x + 1) * 3 + 4 * (x + 5)
        self.assertEqual(total, want)

    def test_changed_defaults(self):
        def f(x, y=1):
            if x:
                return y
            z = [x, y]
            z.extend(z)
            for k in range(2):
                z.append(k)
            d = {"z": z}
            d["y"] = y
            if len(z) > 40:
                d.clear()
            z.sort()
            z.reverse()
            return d["y"] * 10
        for i in range(ROUNDS):
            self.assertEqual(f(i % 3), 1 if i % 3 else 10)
        f.__defaults__ = (4,)
        for i in range(ROUNDS):
            self.assertEqual(f(i % 3), 4 if i % 3 else 40)

    def test_changed_code(self):
        def f(x):
            if x:
                return "old"
            return long_rest(x, [])

        def g(x):
            return "new"
        for i in range(ROUNDS):
            f(i % 3)
        f.__code__ = g.__code__
        for i in range(ROUNDS):
            self.assertEqual(f(i % 3), "new")

    def test_rebound_parameters(self):
        for i in range(ROUNDS):
            x = "s" if i % 3 else i
            got = rebinds(x)
            if i % 3:
                self.assertIs(got, str)
            else:
                self.assertEqual(got, {"x": int, "y": [i, int], "n": 2})
            self.assertEqual(x, "s" if i % 3 else i)

    def test_raises_past_the_tests(self):
        for i in range(ROUNDS):
            x = i % 9 - 6
            try:
                got = fails(x)
            except ValueError as e:
                self.assertLess(x, -3)
                self.assertEqual(e.args, ("bad", x, ["a", "b", "c", "d"]))
                tb = e.__traceback__
                self.assertEqual(tb.tb_frame.f_code.co_name,
                                 "test_raises_past_the_tests")
                self.assertEqual(tb.tb_next.tb_frame.f_code.co_name, "fails")
                self.assertEqual(tb.tb_next.tb_frame.f_locals["x"], x)
                self.assertIsNone(tb.tb_next.tb_next)
            else:
                self.assertEqual(got, x if x > 0 else [1, 2, 3][x])

    def test_frames(self):
        for i in range(ROUNDS):
            got = frames(i % 4 != 0)
            if i % 4:
                self.assertIsNone(got)
            else:
                self.assertEqual(got[0], ("frames", False))
                self.assertEqual(got[1], ("test_frames", None))
                self.assertEqual(got[3:], [3, 0, 1])

    def test_methods_and_recursion(self):
        leaf = [Node(k) for k in range(4)]
        mid = [Node(10 + k, leaf) for k in range(3)]
        top = Node(100, mid)
        for i in range(ROUNDS // 3):
            depth = i % 4
            out = []
            got = top.walk(depth, out)
            want = [100, 133, 133 + 18, 133 + 18][depth]
            self.assertEqual(got, want)
            self.assertEqual(len(out), [0, 1, 4, 16][depth])

    def test_closures(self):
        f, g = closure(3), closure(5)
        log = []
        for i in range(ROUNDS):
            for h, limit in ((f, 3), (g, 5)):
                x = i % 8
                got = h(x, log)
                self.assertEqual(got, -x if x < limit else 4 * x + limit)
        self.assertEqual(len(log), sum(
            (i % 8 >= 3) + (i % 8 >= 5) for i in range(ROUNDS)))

    def test_shared_parameters(self):
        for i in range(ROUNDS // 5):
            values = ["12", "23", "3", "0"]
            got = spread(values, 0, "9")
            self.assertIs(got, values)
            self.assertIs(spread(values, 0, "1"), False)
            self.assertEqual(values, ["2", "3", "", "0"])
            values = ["12", "24", "3", "0"]
            self.assertIs(spread(values, 0, "1"), values)
            self.assertEqual(values, ["2", "4", "3", "0"])
        for i in range(ROUNDS):
            x, limit = i % 5, 2
            got = shares(x, limit)
            if x < limit:
                self.assertEqual(got, x)
                continue
            grow, both = got
            self.assertEqual(both(), (x + 2, 2))
            self.assertEqual(grow(), x + 4)
            self.assertEqual(both(), (x + 4, 2))
            self.assertIsNot(shares(x, limit)[0].__closure__[0],
                             grow.__closure__[0])

    def test_lifetimes(self):
        for i in range(ROUNDS):
            obj = Tracked()
            ref = keeps(obj, i % 3 == 0)
            if i % 3:
                self.assertIs(ref(), obj)
                before = sys.getrefcount(obj)
                keeps(obj, False)
                self.assertEqual(sys.getrefcount(obj), before)
                del obj
                self.assertIsNone(ref())
            else:
                self.assertIsNone(ref)
        # A temporary argument goes with the parameter that held it.
        for i in range(ROUNDS):
            ref = keeps(Tracked(), False)
            self.assertIsNone(ref())

    def test_python_code_in_the_tests(self):
        calls = []

        class Key:
            def __init__(self, n):
                self.n = n

            def __hash__(self):
                calls.append(self.n)
                return hash(self.n)

            def __eq__(self, other):
                return self.n == getattr(other, "n", other)
        keys = [Key(n) for n in range(6)]
        log = []

        def lookup(key, log):
            if key in DONE:
                return key.n
            return long_rest(key.n, log)
        for i in range(ROUNDS):
            n = i % 6
            got = lookup(keys[n], log)
            self.assertEqual(got, n if n % 2 == 0 else 4 * n)
        # (Each test hashed its key once, whichever way the call went.)
        self.assertEqual(calls, [i % 6 for i in range(ROUNDS)])

    def test_recursion_limit(self):
        def down(n):
            if n == 0:
                return 0
            a = [n]
            a.append(n)
            for k in range(1):
                a.append(k)
            b = {"a": a}
            b["n"] = n
            if len(a) > 90:
                b.clear()
            a.sort()
            a.reverse()
            return 1 + down(b["n"] - 1)
        for _ in range(60):
            self.assertEqual(down(50), 50)
        for _ in range(3):
            with self.assertRaises(RecursionError):
                down(10 ** 6)
            self.assertEqual(down(50), 50)

    def test_deepcopy(self):
        shared = [1, 2]
        data = {"a": [1, 2.5, "x", None, (1, (2, shared))], "b": shared,
                "c": {"n": True, "t": (1, 2)}}
        for _ in range(ROUNDS // 10):
            got = copy.deepcopy(data)
            self.assertEqual(got, data)
            self.assertIsNot(got["b"], shared)
            self.assertIs(got["a"][4][1][1], got["b"])
            self.assertIs(got["c"]["t"], data["c"]["t"])

    def test_tracing(self):
        log = []
        for i in range(ROUNDS):
            visit(i % 5, log)
        seen = []

        def trace(frame, event, arg):
            if frame.f_code is visit.__code__:
                seen.append(event)
            return trace
        sys.settrace(trace)
        try:
            visit(1, log)
            visit(2, log)
        finally:
            sys.settrace(None)
        self.assertEqual(seen.count("call"), 2)
        self.assertEqual(seen.count("return"), 2)


if __name__ == "__main__":
    unittest.main()
