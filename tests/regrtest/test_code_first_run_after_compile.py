"""Code a function reaches only after it was compiled (a later loop, a
branch no earlier call took, a handler) runs the same as code that ran
from the start: with the right values, in the right order, whatever kind
of receiver or callee its sites then see, and while an activation is in
the middle of it."""
import unittest


class Box:
    def __init__(self, v):
        self.v = v

    def get(self):
        return self.v

    @property
    def twice(self):
        return self.v * 2


class Other:
    v = "other"

    def get(self):
        return "other-get"

    twice = "other-twice"


def helper(a, b=3):
    return a + b


def phases(n, d, items, box):
    acc = 0
    for i in range(n):
        acc += i & 3
    out = []
    for i in range(n):
        out.append(d.get(i & 7, -1))
    s = 0
    for i in range(n):
        s += box.get() + box.twice + helper(i)
    words = []
    for i in range(n):
        words.append(items[i % len(items)].upper())
    t = 0
    for i in range(n):
        for j in range(2):
            t += len(str(i + j))
    return acc, sum(out), s, words[-3:], t


def expect_phases(n, d, items, box):
    acc = sum(i & 3 for i in range(n))
    out = sum(d.get(i & 7, -1) for i in range(n))
    s = sum(box.v + box.v * 2 + i + 3 for i in range(n))
    words = [items[i % len(items)].upper() for i in range(n)][-3:]
    t = sum(len(str(i + j)) for i in range(n) for j in range(2))
    return acc, out, s, words, t


def branchy(x, mode, log):
    r = x + 1
    if mode == 1:
        r = helper(r, b=x)
        log.append(("one", r))
    elif mode == 2:
        try:
            r = {"a": 1}[str(x)]
        except KeyError as e:
            r = len(e.args) + x
            log.append(("two", r))
    elif mode == 3:
        r = Box(x).get() + Box(x).twice
        log.append(("three", r))
    return r


def branchy_plain(x, mode):
    r = x + 1
    if mode == 1:
        return r + x
    if mode == 2:
        return 1 + x
    if mode == 3:
        return 3 * x
    return r


def receivers(n, objs):
    acc = 0
    for i in range(n):
        acc += i
    got = []
    for i in range(n):
        o = objs[i % len(objs)]
        got.append((o.get(), o.twice))
    return acc, got


def unwinds(n):
    acc = 0
    for i in range(n):
        acc ^= i
    caught = 0
    for i in range(n):
        try:
            if i % 3 == 0:
                raise ValueError(i)
            acc += int("1")
        except ValueError as e:
            caught += e.args[0] % 5
        finally:
            acc += 1
    return acc, caught


def suspended(n):
    total = 0
    for i in range(n):
        total += i
    for i in range(n):
        total += yield helper(i)
    return total


def closure_phases(n):
    seen = []

    def note(x):
        seen.append(x)
        return len(seen)

    k = 0
    for i in range(n):
        k += i & 1
    for i in range(n):
        k += note(i)
    return k, len(seen)


class Phases(unittest.TestCase):
    def test_later_loops(self):
        d = {i: i * i for i in range(6)}
        items = ["ab", "cd", "ef"]
        for n in (3, 40, 700, 6000):
            box = Box(n)
            self.assertEqual(phases(n, d, items, box), expect_phases(n, d, items, box))

    def test_branches_taken_later(self):
        log = []
        for x in range(4000):
            self.assertEqual(branchy(x, 0, log), x + 1)
        self.assertEqual(log, [])
        for mode in (1, 2, 3):
            for x in range(3000):
                self.assertEqual(branchy(x, mode, log), branchy_plain(x, mode), (mode, x))
        self.assertEqual(len(log), 9000)
        self.assertEqual(log[0], ("one", 1))
        self.assertEqual(log[3000], ("two", 1))
        self.assertEqual(log[6000], ("three", 0))
        self.assertEqual(log[-1], ("three", 3 * 2999))

    def test_receiver_kinds_in_a_later_loop(self):
        objs = [Box(1), Other(), Box(5), Other()]
        for n in (5, 5000):
            acc, got = receivers(n, objs)
            self.assertEqual(acc, n * (n - 1) // 2)
            self.assertEqual(len(got), n)
            self.assertEqual(
                got[:4],
                [(1, 2), ("other-get", "other-twice"), (5, 10), ("other-get", "other-twice")],
            )
            self.assertEqual(got[-4:], got[:4] if n % 4 == 0 else got[-4:])

    def test_handlers_in_a_later_loop(self):
        for n in (4, 5000):
            acc = 0
            for i in range(n):
                acc ^= i
            caught = 0
            for i in range(n):
                if i % 3 == 0:
                    caught += i % 5
                else:
                    acc += 1
                acc += 1
            self.assertEqual(unwinds(n), (acc, caught))

    def test_generator_suspended_in_a_later_loop(self):
        for n in (3, 4000):
            g = suspended(n)
            got = [next(g)]
            try:
                for i in range(n):
                    got.append(g.send(i))
            except StopIteration as stop:
                total = stop.value
            self.assertEqual(got, [i + 3 for i in range(n)])
            self.assertEqual(total, n * (n - 1))

    def test_closure_in_a_later_loop(self):
        for n in (3, 5000):
            self.assertEqual(
                closure_phases(n), (n // 2 + n * (n + 1) // 2, n)
            )

    def test_recursion_into_a_branch_taken_later(self):
        def walk(node, depth):
            if depth == 0:
                return 1
            if isinstance(node, list):
                return sum(walk(x, depth - 1) for x in node)
            return node.get() if hasattr(node, "get") else 1

        flat = [1, 2, 3]
        for _ in range(3000):
            self.assertEqual(walk(flat, 1), 3)
        deep = [[Box(2), Box(3)], [Box(4)], 7]
        for _ in range(3000):
            self.assertEqual(walk(deep, 3), 10)


if __name__ == "__main__":
    unittest.main()
