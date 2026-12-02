"""A function with `**kwargs` and a leaf-like body, called without
keywords, runs through the direct call lane (it took the general pushed
path): results, a fresh dictionary per call, methods, errors and
recursion match. `+` and `*` on list and tuple subclasses that keep
their base's methods stay in compiled code, with `+=` still extending a
list subclass in place. A `datetime.time`'s fields read by position
match its attributes."""

import unittest
from datetime import time, timedelta, timezone

N = 300


def kw_leaf(a, **kw):
    return a + 1


def kw_len(a, **kw):
    return len(kw) + a


def kw_keep(a, b=5, **kw):
    kw["seen"] = a
    return kw


def kw_branch(a, **kw):
    if kw:
        return -1
    return a * 2


def kw_raise(a, **kw):
    return a / kw.get("d", 0)


class KwMethods:
    def __init__(self, base, **options):
        self.base = base
        self.options = options

    def plus(self, a, **kw):
        return self.base + a

    @staticmethod
    def static(a, **kw):
        return a + len(kw)

    @classmethod
    def make(cls, base, **options):
        return cls(base, **options)


class VarKeywordCalls(unittest.TestCase):
    def test_called_without_keywords(self):
        total = 0
        for i in range(N * 10):
            total += kw_leaf(i) + kw_len(i) + kw_branch(i)
        self.assertEqual(total, sum((i + 1) + i + 2 * i for i in range(N * 10)))

    def test_mixed_call_shapes_at_one_site(self):
        got = []
        for i in range(N):
            kw = {"x": 1} if i & 1 else {}
            got.append((kw_len(i, **kw), kw_branch(i, **kw), kw_leaf(a=i)))
        self.assertEqual(got, [((i & 1) + i, -1 if i & 1 else 2 * i, i + 1) for i in range(N)])

    def test_each_call_gets_its_own_dict(self):
        seen = []
        for i in range(N):
            d = kw_keep(i)
            seen.append(d)
            self.assertEqual(d, {"seen": i})
        self.assertEqual(len({id(d) for d in seen}), N)
        self.assertEqual(kw_keep(1, 2), {"seen": 1})
        self.assertEqual(kw_keep(1, z=3), {"z": 3, "seen": 1})
        self.assertEqual(kw_keep(a=4), {"seen": 4})

    def test_methods(self):
        k = KwMethods(10)
        total = 0
        for i in range(N * 10):
            total += k.plus(i) + KwMethods.static(i) + k.static(i)
        self.assertEqual(total, sum(10 + i + i + i for i in range(N * 10)))
        for i in range(N):
            m = KwMethods.make(i)
            n = KwMethods(i)
        self.assertEqual((m.base, m.options, n.options), (N - 1, {}, {}))
        self.assertIsNot(m.options, n.options)
        self.assertEqual(KwMethods(1, a=2).options, {"a": 2})

    def test_errors(self):
        for i in range(20):
            with self.assertRaises(ZeroDivisionError):
                kw_raise(i)
            with self.assertRaises(TypeError):
                kw_leaf()
            with self.assertRaises(TypeError):
                kw_leaf(1, 2)
            with self.assertRaises(TypeError):
                kw_leaf(1, a=2)
        self.assertEqual(kw_raise(6, d=3), 2.0)

    def test_recursion_and_closures(self):
        def walk(n, **kw):
            return 0 if n == 0 else 1 + walk(n - 1)

        def outer(k):
            def inner(a, **kw):
                return a + k

            return inner

        add = outer(7)
        total = 0
        for i in range(N):
            total += walk(5) + add(i)
        self.assertEqual(total, sum(5 + i + 7 for i in range(N)))


class SeqL(list):
    pass


class SeqT(tuple):
    pass


class SeqLoud(list):
    def __add__(self, other):
        return "added"

    def __mul__(self, n):
        return "times"


class SubclassSequenceOperators(unittest.TestCase):
    def test_hot_concatenation_and_repetition(self):
        a, b, t = SeqL([1, 2]), SeqL([3]), SeqT((4, 5))
        total = 0
        for i in range(N * 10):
            total += len(a + b) + len(a + [i]) + len([i] + b) + len(a * 2) + len(3 * b)
            total += len(t + t) + len(t + (i,)) + len(t * 2)
        self.assertEqual(total, N * 10 * (3 + 3 + 2 + 4 + 3 + 4 + 3 + 4))
        self.assertIs(type(a + b), list)
        self.assertIs(type(t + t), tuple)
        self.assertEqual((a, b, t), ([1, 2], [3], (4, 5)))

    def test_in_place_forms(self):
        a = SeqL([1])
        keep = a
        for i in range(N):
            a += [i]
        self.assertIs(a, keep)
        self.assertIs(type(a), SeqL)
        self.assertEqual(len(a), N + 1)
        a *= 2
        self.assertIs(a, keep)
        self.assertEqual(len(a), 2 * (N + 1))
        t = SeqT((1,))
        for i in range(N):
            t += (i,)
        self.assertIs(type(t), tuple)
        self.assertEqual(len(t), N + 1)

    def test_overrides_and_mismatches(self):
        loud, plain = SeqLoud([1]), SeqL([2])
        for _ in range(N):
            got = (loud + plain, loud * 2, plain + loud)
        self.assertEqual(got, ("added", "times", [2, 1]))
        for bad in (lambda: plain + (1,), lambda: plain + SeqT((1,)), lambda: plain * 1.5, lambda: plain + None):
            for _ in range(5):
                with self.assertRaises(TypeError):
                    bad()



class TimeFields(unittest.TestCase):
    def test_hash_compare_and_format_agree_with_fields(self):
        tz = timezone(timedelta(hours=2))
        for i in range(N):
            t = time(i % 24, i % 60, (i * 7) % 60, i * 1000 % 1000000)
            u = time(i % 24, i % 60, (i * 7) % 60, i * 1000 % 1000000, tz, fold=i & 1)
            self.assertEqual((t.hour, t.minute, t.second, t.microsecond), (i % 24, i % 60, (i * 7) % 60, i * 1000 % 1000000))
            self.assertEqual(hash(t), hash(t.replace()))
            self.assertEqual(t, t.replace(fold=1))
            self.assertEqual(u, u.replace(fold=0))
            self.assertEqual(u.isoformat()[:8], t.isoformat()[:8])
            self.assertTrue(u.isoformat().endswith("+02:00"))
            self.assertIs(u.tzinfo, tz)
            self.assertEqual(u.fold, i & 1)

    def test_subclass_fields(self):
        class T(time):
            pass

        for i in range(N):
            t = T(i % 24, 1, 2, 3)
            self.assertEqual((t.hour, t.minute, t.second, t.microsecond, hash(t) == hash(time(i % 24, 1, 2, 3))), (i % 24, 1, 2, 3, True))
            self.assertEqual(t, time(i % 24, 1, 2, 3))


if __name__ == "__main__":
    unittest.main()
