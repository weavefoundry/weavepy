"""Small functions that call other small functions, run as callbacks.

A function that only computes from its arguments is evaluated without a
frame when a builtin calls it (`map`, `sorted`'s key, `filter`), and once
warm its evaluation is compiled. The compiled form reads a global in line
for any function over the same namespaces (a lambda is a new function
each time its expression runs), and compiles a helper it calls in line
behind a check that the name still holds that helper. These tests pin
what must keep working around those shortcuts: rebinding the helper,
functions sharing code over different namespaces, replaced code objects,
helpers that raise, and the comparisons of plain instances beside those
of value subclasses.
"""

import enum
import functools
import heapq
import itertools
import types
import unittest
from collections import namedtuple

ROUNDS = 40
XS = [(i * 7919) % 101 for i in range(800)]
SCALE = 3


def helper(v):
    return v * 2 + 1


def other_helper(v):
    return v - 1000


def looping_helper(v):
    total = 0
    for k in range(3):
        total += v + k
    return total


def defaulted_helper(v, bump=5):
    return v + bump


def two_deep(v):
    return helper(v) + 1


def three_deep(v):
    return two_deep(v) * 2


def divide(v):
    return 1000 // (v - 50)


def twice(v):
    return helper(v) - helper(v + 1)


def scaled(v):
    return v * SCALE


def run(f):
    return [f(x) for x in XS]


class GlobalCallees(unittest.TestCase):
    def tearDown(self):
        globals()["helper"] = HELPER
        globals()["SCALE"] = 3

    def test_fresh_lambdas_share_the_compiled_form(self):
        want = [x * 2 + 1 + x for x in XS]
        for _ in range(ROUNDS):
            self.assertEqual(list(map(lambda v: helper(v) + v, XS)), want)
        self.assertEqual(sorted(XS, key=lambda v: helper(v))[:3], sorted(XS)[:3])
        self.assertEqual(list(filter(lambda v: helper(v) % 3 == 0, XS)), [x for x in XS if (2 * x + 1) % 3 == 0])
        self.assertEqual(functools.reduce(lambda a, b: a + helper(b), XS, 0), sum(2 * x + 1 for x in XS))

    def test_rebinding_the_helper(self):
        f = lambda v: helper(v) + 1  # noqa: E731
        for _ in range(ROUNDS):
            self.assertEqual(list(map(f, XS)), [2 * x + 2 for x in XS])
        g = globals()
        for replacement, expect in (
            (other_helper, lambda x: x - 999),
            (abs, lambda x: x + 1),
            (looping_helper, lambda x: 3 * x + 4),
            (defaulted_helper, lambda x: x + 6),
            (lambda v: v, lambda x: x + 1),
            (HELPER, lambda x: 2 * x + 2),
        ):
            g["helper"] = replacement
            for _ in range(3):
                self.assertEqual(list(map(f, XS)), [expect(x) for x in XS])
        g["helper"] = HELPER
        for _ in range(ROUNDS):
            self.assertEqual(list(map(f, XS)), [2 * x + 2 for x in XS])

    def test_changing_a_global_value_between_calls(self):
        g = globals()
        for round_ in range(ROUNDS):
            g["SCALE"] = round_ % 5
            self.assertEqual(list(map(scaled, XS)), [x * (round_ % 5) for x in XS])
            self.assertEqual(list(map(lambda v: v * SCALE + 1, XS)), [x * (round_ % 5) + 1 for x in XS])
            g["unrelated_%d" % round_] = round_
        for round_ in range(ROUNDS):
            del g["unrelated_%d" % round_]

    def test_one_code_object_over_two_namespaces(self):
        source = "def helper(v):\n    return v + OFFSET\ndef use(v):\n    return helper(v) * 2\n"
        code = compile(source, "<two namespaces>", "exec")
        first, second = {"OFFSET": 1}, {"OFFSET": 100}
        exec(code, first)
        exec(code, second)
        self.assertIs(first["use"].__code__, second["use"].__code__)
        for _ in range(ROUNDS):
            self.assertEqual(list(map(first["use"], XS)), [(x + 1) * 2 for x in XS])
            self.assertEqual(list(map(second["use"], XS)), [(x + 100) * 2 for x in XS])
        moved = types.FunctionType(first["use"].__code__, {"helper": lambda v: -v})
        for _ in range(3):
            self.assertEqual(list(map(moved, XS)), [-x * 2 for x in XS])
            self.assertEqual(list(map(first["use"], XS)), [(x + 1) * 2 for x in XS])
        second["OFFSET"] = 7
        self.assertEqual(list(map(second["use"], XS)), [(x + 7) * 2 for x in XS])

    def test_own_builtins(self):
        namespace = {"__builtins__": {"abs": lambda v: v + 0.5}}
        exec("def use(v):\n    return abs(v - 50)\n", namespace)
        plain = {}
        exec("def use(v):\n    return abs(v - 50)\n", plain)
        for _ in range(ROUNDS):
            self.assertEqual(list(map(plain["use"], XS)), [abs(x - 50) for x in XS])
            self.assertEqual(list(map(namespace["use"], XS)), [x - 50 + 0.5 for x in XS])

    def test_deeper_and_repeated_calls(self):
        for _ in range(ROUNDS):
            self.assertEqual(run(three_deep), [(2 * x + 2) * 2 for x in XS])
            self.assertEqual(list(map(twice, XS)), [-2 for _ in XS])
            self.assertEqual(list(map(lambda v: two_deep(v) - helper(v), XS)), [1 for _ in XS])

    def test_replacing_a_helpers_code(self):
        def local_helper(v):
            return v + 1

        def replacement(v):
            return v * 10

        namespace = {"local_helper": local_helper}
        exec("def use(v):\n    return local_helper(v) + 2\n", namespace)
        use = namespace["use"]
        for _ in range(ROUNDS):
            self.assertEqual(list(map(use, XS)), [x + 3 for x in XS])
        local_helper.__code__ = replacement.__code__
        for _ in range(3):
            self.assertEqual(list(map(use, XS)), [x * 10 + 2 for x in XS])

    def test_a_helper_that_raises(self):
        f = lambda v: divide(v) + 1  # noqa: E731
        safe = [x for x in XS if x != 50]
        for _ in range(ROUNDS):
            self.assertEqual(list(map(f, safe)), [1000 // (x - 50) + 1 for x in safe])
        frames = []
        try:
            list(map(f, XS))
        except ZeroDivisionError as exc:
            tb = exc.__traceback__
            while tb is not None:
                frames.append(tb.tb_frame.f_code.co_name)
                tb = tb.tb_next
        self.assertEqual(frames[-2:], ["<lambda>", "divide"])

    def test_other_callers(self):
        Item = namedtuple("Item", "x")
        items = [Item(x) for x in XS]
        for _ in range(ROUNDS // 4):
            self.assertEqual(max(items, key=lambda o: helper(o.x)).x, max(XS))
            self.assertEqual(min(XS, key=two_deep), min(XS))
            self.assertEqual(
                list(itertools.accumulate(XS[:50], lambda a, b: helper(a) % 97 + b))[-1],
                functools.reduce(lambda a, b: (2 * a + 1) % 97 + b, XS[:50]),
            )
            self.assertEqual(
                [k for k, _ in itertools.groupby(sorted(XS), key=lambda v: helper(v) // 50)],
                sorted({(2 * x + 1) // 50 for x in XS}),
            )
            self.assertEqual(any(helper(v) > 500 for v in XS), False)
            self.assertEqual(sum(helper(v) for v in XS), sum(2 * x + 1 for x in XS))


HELPER = helper


class Plain:
    __slots__ = ("x", "y")

    def __init__(self, x, y):
        self.x = x
        self.y = y

    def __lt__(self, other):
        return self.x < other.x

    def __eq__(self, other):
        return self.x == other.x and self.y == other.y

    def __hash__(self):
        return hash((self.x, self.y))


class Shy:
    def __init__(self, x):
        self.x = x

    def __lt__(self, other):
        if not isinstance(other, Shy):
            return NotImplemented
        return self.x < other.x

    def __gt__(self, other):
        if not isinstance(other, Shy):
            return NotImplemented
        return self.x > other.x


class Level(enum.IntEnum):
    LOW = 1
    MID = 5
    HIGH = 9


Pair = namedtuple("Pair", "a b")


class Comparisons(unittest.TestCase):
    def test_plain_instances_in_native_containers(self):
        items = [Plain((i * 7919) % 101, i) for i in range(60)]
        for _ in range(60):
            heap = []
            for item in items:
                heapq.heappush(heap, item)
            drained = [heapq.heappop(heap).x for _ in range(len(heap))]
            self.assertEqual(drained, sorted(i.x for i in items))
            self.assertEqual(items.index(items[40]), 40)
            self.assertEqual(items.count(items[5]), 1)
            self.assertIn(Plain(items[7].x, 7), items)
            self.assertEqual(max(items).x, max(i.x for i in items))
            self.assertEqual([i.x for i in sorted(items)], sorted(i.x for i in items))

    def test_value_subclasses_beside_plain_instances(self):
        pairs = [Pair((i * 31) % 17, i) for i in range(40)]
        levels = [Level.MID, Level.LOW, Level.HIGH] * 10
        for _ in range(60):
            self.assertEqual(sorted(pairs), sorted(tuple(p) for p in pairs))
            self.assertTrue(pairs[3] < (99, 0) and (0, -1) < pairs[3])
            self.assertEqual(max(levels), 9)
            self.assertEqual(sorted(levels)[:10], [Level.LOW] * 10)
            self.assertTrue(Level.LOW < 3 < Level.MID)
            self.assertEqual(min(pairs + [(0, -5)]), (0, -5))
            self.assertIn((pairs[4].a, 4), pairs)
            self.assertEqual(levels.index(Level.HIGH), 2)

    def test_mixed_operands_keep_the_protocol(self):
        shy = [Shy(3), Shy(1), Shy(2)]
        for _ in range(200):
            self.assertEqual([s.x for s in sorted(shy)], [1, 2, 3])
            with self.assertRaises(TypeError):
                sorted([Shy(1), 2])
            with self.assertRaises(TypeError):
                Shy(1) < Level.LOW
            with self.assertRaises(TypeError):
                Pair(1, 2) < Shy(1)
            self.assertNotEqual(Shy(1), Pair(1, 2))
            self.assertNotEqual(Level.LOW, Shy(1))


if __name__ == "__main__":
    unittest.main()
