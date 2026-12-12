"""Builtin method calls in hot loops whose arguments are computed (an
arithmetic expression, an attribute, a subscript, a call's result): the
same results, errors and release order as the plain calls, whatever the
operands turn out to be."""
import unittest

SIZES = (3, 400, 30000)


class Box:
    def __init__(self, k, name="n"):
        self.k = k
        self.name = name


def set_adds(n):
    s = set()
    for i in range(n):
        s.add(i & 7)
        s.add(i % 5 + 100)
        s.discard(i - 3)
    return sorted(s)


def dict_gets(n, d):
    t = 0
    for i in range(n):
        t += d.get(i & 15, -1)
        t += d.get(i + 1, 0) + d.get(i * 2, 0)
    return t


def str_probes(n, s):
    t = 0
    for i in range(n):
        t += s.find("c", i & 7)
        t += s.startswith("bc", i % 4)
        t += s.count("a", i >> 1)
    return t


def list_edits(n):
    l = [0, 1, 2, 3]
    for i in range(n):
        l.insert(i & 3, i)
        l.pop(i % 3)
    return l


def with_operands(n, a, b):
    s = set()
    d = {}
    for i in range(n):
        s.add(a + b)
        d[i & 3] = d.get(a * b, 0)
    return s, d


def unbound_operand(n, flag):
    s = set()
    late = 6
    for i in range(n):
        if flag and i == n - 1:
            del late
        s.add(late & 3)
    return s


def by_attribute(n, o, d, s):
    t = 0
    for i in range(n):
        t += d.get(o.k, 0)
        s.add(o.name)
        t += len(s)
    return t


def by_subscript(n, keys, d):
    t = 0
    for i in range(n):
        t += d.get(keys[i & 3], 0)
        t += d.get(keys[0], 0)
    return t


def by_call(n):
    s = set()
    d = {}
    for i in range(n):
        s.add(str(i & 15))
        d.setdefault(str(i & 7), []).append(i)
    return sorted(s), sorted(d)


def self_argument(n, t):
    o = Box(t)
    c = 0
    for i in range(n):
        c += t.count(o.k) + t.find(o.k)
    return c


def temporary_receivers(n, o):
    t = 0
    for i in range(n):
        t += [1, 2, o.k, 2].count(o.k)
        t += {o.k: 5}.get(o.k, 0)
        t += len("a-b".split(o.name))
    return t


def many_kinds(n, recv):
    out = []
    for i in range(n):
        out.append(recv.count(i & 1))
    return out[-3:]


class Counted:
    alive = 0
    log = []

    def __init__(self, v):
        self.v = v
        Counted.alive += 1

    def __del__(self):
        Counted.alive -= 1
        Counted.log.append(self.v)

    def __eq__(self, other):
        return isinstance(other, Counted) and other.v == self.v

    def __hash__(self):
        return hash(self.v)


class Noisy:
    calls = 0

    def __init__(self, v):
        self.v = v

    def __and__(self, other):
        Noisy.calls += 1
        return self.v & other

    def __add__(self, other):
        Noisy.calls += 1
        return self.v + other


def noisy_operand(n, x):
    s = set()
    for i in range(n):
        s.add(x & 7)
        s.add(x + 1)
    return s


def finalized_arguments(n):
    l = [1, 2, 3]
    seen = []
    for i in range(n):
        l.count(Counted(i))
        seen.append(Counted.alive)
    return seen


class ComputedArguments(unittest.TestCase):
    def test_set_methods(self):
        for n in SIZES:
            want = set()
            for i in range(n):
                want.add(i & 7)
                want.add(i % 5 + 100)
                want.discard(i - 3)
            self.assertEqual(set_adds(n), sorted(want))

    def test_dict_get(self):
        d = {k: k * 3 for k in range(0, 40, 2)}
        d[True] = 7
        for n in SIZES:
            want = 0
            for i in range(n):
                k = i & 15
                want += d[k] if k in d else -1
                want += d[i + 1] if i + 1 in d else 0
                want += d[i * 2] if i * 2 in d else 0
            self.assertEqual(dict_gets(n, d), want)

    def test_str_methods(self):
        s = "abcabcabcab"
        for n in SIZES:
            want = 0
            for i in range(n):
                want += s[i & 7:].find("c") + (i & 7) if "c" in s[i & 7:] else -1
                want += s[i % 4:i % 4 + 2] == "bc"
                want += s[i >> 1:].count("a")
            self.assertEqual(str_probes(n, s), want)

    def test_list_methods(self):
        for n in SIZES:
            l = [0, 1, 2, 3]
            for i in range(n):
                l[i & 3:i & 3] = [i]
                del l[i % 3]
            self.assertEqual(list_edits(n), l)

    def test_operand_kinds(self):
        big = 1 << 62
        for n in SIZES:
            s, d = with_operands(n, 3, 4)
            self.assertEqual((s, d.get(0)), ({7}, 0))
            s, d = with_operands(n, big, big)
            self.assertEqual(s, {1 << 63})
            s, d = with_operands(n, 1.5, 2)
            self.assertEqual(s, {3.5})
            s, d = with_operands(n, True, 2)
            self.assertEqual(s, {3})
            self.assertIs(type(next(iter(s))), int)
            with self.assertRaises(TypeError):
                with_operands(n, "ab", "cd")
            with self.assertRaises(TypeError):
                with_operands(n, None, 1)

    def test_errors_from_the_argument(self):
        def div(n, k):
            s = set()
            for i in range(n):
                s.add(i // k)
                s.add(i % k)
            return s

        def shift(n, k):
            s = set()
            for i in range(n):
                s.add(i << k)
                s.add(i >> k)
            return s

        for n in SIZES:
            self.assertEqual(div(n, 4), {i // 4 for i in range(n)} | {i % 4 for i in range(n)})
            self.assertEqual(div(n, -4), {i // -4 for i in range(n)} | {i % -4 for i in range(n)})
            with self.assertRaises(ZeroDivisionError):
                div(n, 0)
            self.assertEqual(shift(n, 2), {i << 2 for i in range(n)} | {i >> 2 for i in range(n)})
            self.assertEqual(shift(n, 70), {i << 70 for i in range(n)} | {0})
            with self.assertRaises(ValueError):
                shift(n, -1)
            self.assertEqual(unbound_operand(n, False), {2})
            with self.assertRaises(UnboundLocalError):
                unbound_operand(n, True)

    def test_errors_from_the_method(self):
        def pops(n, d):
            misses = 0
            for i in range(n):
                try:
                    d.pop(i + 5)
                except KeyError as e:
                    misses += e.args[0] == i + 5
            return misses

        def removes(n, l):
            misses = 0
            for i in range(n):
                try:
                    l.remove(i * 2)
                except ValueError:
                    misses += 1
            return misses

        def unhashable(n, d, o):
            for i in range(n):
                d.get(o.k)

        for n in SIZES:
            d = {k: 1 for k in range(0, n + 5, 3)}
            hits = sum(1 for i in range(n) if i + 5 in d)
            self.assertEqual(pops(n, d), n - hits)
            l = [0, 2, 2, 4]
            self.assertEqual(removes(n, l), n - min(n, 3))
            self.assertEqual(l, [2, 2, 4][min(n, 3) - 1:] if n < 3 else [2])
            with self.assertRaises(TypeError):
                unhashable(n, {}, Box([]))

    def test_operator_methods_run_once(self):
        for n in SIZES:
            Noisy.calls = 0
            self.assertEqual(noisy_operand(n, Noisy(13)), {5, 14})
            self.assertEqual(Noisy.calls, 2 * n)

    def test_attribute_arguments(self):
        for n in SIZES:
            s = set()
            self.assertEqual(by_attribute(n, Box(4, "x"), {4: 10}, s), 11 * n)
            self.assertEqual(s, {"x"})
            self.assertEqual(by_attribute(n, Box("k", 2.5), {"k": 1}, set()), 2 * n)
            self.assertEqual(by_attribute(n, Box(None, None), {None: 3}, set()), 4 * n)

    def test_subscript_arguments(self):
        keys = ["a", "b", "c", "d"]
        d = {"a": 1, "c": 5}
        for n in SIZES:
            want = sum(d.get(keys[i & 3], 0) for i in range(n)) + n
            self.assertEqual(by_subscript(n, keys, d), want)
            self.assertEqual(by_subscript(n, (1, 2.0, True, None), {1: 2, None: 4}), sum((2, 0, 2, 4)[i & 3] for i in range(n)) + 2 * n)

    def test_fresh_arguments(self):
        for n in SIZES:
            s, d = by_call(n)
            self.assertEqual(s, sorted({str(i & 15) for i in range(n)}))
            self.assertEqual(d, sorted({str(i & 7) for i in range(n)}))

    def test_receiver_as_its_own_argument(self):
        for n in SIZES:
            self.assertEqual(self_argument(n, "abcab"), n)

    def test_temporary_receivers(self):
        for n in SIZES:
            self.assertEqual(temporary_receivers(n, Box(2, "-")), 10 * n)
            self.assertEqual(temporary_receivers(n, Box("x", "q")), 7 * n)

    def test_receiver_kinds_at_one_site(self):
        for n in SIZES:
            for recv, counts in (
                ([0, 1, 1], (1, 2)),
                ((0, 0, 1), (2, 1)),
                (b"\x00\x01\x01\x01", (1, 3)),
                ([0, 1, 1], (1, 2)),
            ):
                want = [counts[i & 1] for i in range(n)][-3:]
                self.assertEqual(many_kinds(n, recv), want)

    def test_arguments_finalized_after_each_call(self):
        for n in SIZES:
            Counted.alive = 0
            Counted.log = []
            self.assertEqual(finalized_arguments(n), [0] * n)
            self.assertEqual(Counted.log, list(range(n)))


if __name__ == "__main__":
    unittest.main()
