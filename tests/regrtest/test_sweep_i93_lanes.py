"""Lanes found by the i93 sweep: datetime shifts across days, weak
reference reuse, and dropped native callables."""

import datetime
import gc
import unittest
import weakref

N = 300

D = datetime.datetime
TD = datetime.timedelta


class DatetimeShiftTests(unittest.TestCase):
    CASES = [
        (D(2024, 5, 17, 12, 30, 45), TD(days=1)),
        (D(2024, 5, 31, 23, 59, 59, 999999), TD(microseconds=1)),
        (D(2024, 2, 28, 1), TD(days=1)),
        (D(2023, 2, 28, 1), TD(days=1)),
        (D(2024, 12, 31, 18), TD(hours=7)),
        (D(2024, 1, 1, 0), TD(microseconds=-1)),
        (D(2024, 3, 1, 5), TD(days=-1, hours=-6)),
        (D(2000, 1, 15), TD(days=400)),
        (D(2000, 1, 15), TD(days=-4000, seconds=3)),
        (D(1, 1, 1, 0, 0, 1), TD(seconds=-1)),
        (D(9999, 12, 31, 23, 59), TD(seconds=59, microseconds=999999)),
        (D(2024, 5, 17, 12, tzinfo=datetime.timezone.utc), TD(days=20)),
        (D(2024, 11, 3, 1, 30, fold=1), TD(days=1)),
    ]

    def test_add_and_sub(self):
        def run(x, y):
            out = None
            for i in range(N):
                out = (x + y, x - y, y + x)
            return out

        for x, y in self.CASES:
            a, s, r = run(x, y)
            self.assertEqual(a, r)
            self.assertEqual(a - x, y)
            self.assertEqual(x - s, y)
            self.assertEqual(a.fold, 0)
            self.assertIs(a.tzinfo, x.tzinfo)
            self.assertEqual(
                a.toordinal() * 86400 * 10**6
                + (a.hour * 3600 + a.minute * 60 + a.second) * 10**6
                + a.microsecond,
                x.toordinal() * 86400 * 10**6
                + (x.hour * 3600 + x.minute * 60 + x.second) * 10**6
                + x.microsecond
                + (y.days * 86400 + y.seconds) * 10**6
                + y.microseconds,
            )

    def test_known_results(self):
        self.assertEqual(D(2024, 2, 28, 1) + TD(days=1), D(2024, 2, 29, 1))
        self.assertEqual(D(2023, 2, 28, 1) + TD(days=1), D(2023, 3, 1, 1))
        self.assertEqual(D(2024, 12, 31, 18) + TD(hours=7), D(2025, 1, 1, 1))
        self.assertEqual(D(2024, 1, 1) - TD(microseconds=1),
                         D(2023, 12, 31, 23, 59, 59, 999999))
        self.assertEqual(D(2000, 1, 15) + TD(days=400), D(2001, 2, 18))

    def test_out_of_range_raises(self):
        for x, y in (
            (D(9999, 12, 31, 23), TD(hours=1)),
            (D(1, 1, 1), TD(microseconds=-1)),
            (D(2000, 1, 1), TD(days=999999999)),
            (D(2000, 1, 1), TD(days=-999999999)),
        ):
            for i in range(30):
                with self.assertRaises(OverflowError):
                    x + y

    def test_subclass_result(self):
        class Sub(D):
            pass

        x = Sub(2024, 5, 31, 12)
        out = None
        for i in range(N):
            out = x + TD(days=1)
        self.assertEqual(out, D(2024, 6, 1, 12))


class C:
    pass


class WeakrefReuseTests(unittest.TestCase):
    def test_plain_refs_are_shared(self):
        o = C()
        held = weakref.ref(o)
        for i in range(N):
            r = weakref.ref(o)
            self.assertIs(r, held)
            self.assertIs(r(), o)

    def test_callbacks_and_subclasses_are_not_shared(self):
        o = C()
        held = weakref.ref(o)
        calls = []
        cb = weakref.ref(o, lambda r: calls.append(1))
        self.assertIsNot(cb, held)

        class R(weakref.ref):
            pass

        self.assertIsNot(R(o), held)
        p = weakref.proxy(o)
        self.assertIs(weakref.proxy(o), p)
        del o
        gc.collect()
        self.assertEqual(calls, [1])
        self.assertIsNone(held())

    def test_short_lived_refs(self):
        o = C()
        out = None
        for i in range(N):
            out = weakref.ref(o)()
        self.assertIs(out, o)
        self.assertEqual(weakref.getweakrefcount(o), 0)
        r = weakref.ref(o)
        self.assertEqual(weakref.getweakrefcount(o), 1)
        self.assertEqual(weakref.getweakrefs(o), [r])


class MapOverGroupTests(unittest.TestCase):
    def test_statistics_sum_shape(self):
        import itertools

        def ratio(x):
            try:
                return x.as_integer_ratio()
            except AttributeError:
                return (x, 1)

        def run(data):
            out = None
            for i in range(N):
                count = 0
                partials = {}
                for typ, values in itertools.groupby(data, type):
                    for n, d in map(ratio, values):
                        count += 1
                        partials[d] = partials.get(d, 0) + n
                out = (count, partials)
            return out

        self.assertEqual(run(list(range(40))), (40, {1: 780}))
        self.assertEqual(run([1, 2, 0.5, 0.25, 3]), (5, {1: 6, 2: 1, 4: 1}))
        self.assertEqual(run([1, 2.0, 2]), (3, {1: 5}))

    def test_group_invalidated_and_mixed_steps(self):
        import itertools

        for i in range(N):
            g = itertools.groupby("aaabbbcc")
            k1, grp1 = next(g)
            m = map(str.upper, grp1)
            self.assertEqual(next(m), "A")
            k2, grp2 = next(g)
            self.assertEqual(list(m), [])
            self.assertEqual(list(map(str.upper, grp2)), ["B", "B", "B"])
            k3, grp3 = next(g)
            self.assertEqual(next(grp3), "c")
            self.assertEqual(list(map(ord, grp3)), [99])

    def test_callback_raises_keeps_item(self):
        import itertools

        def f(x):
            if x == 3:
                raise ValueError(x)
            return x * 2

        for i in range(50):
            k, grp = next(itertools.groupby([1, 2, 3, 4], key=lambda v: 0))
            m = map(f, grp)
            self.assertEqual(next(m), 2)
            self.assertEqual(next(m), 4)
            with self.assertRaises(ValueError):
                next(m)
            self.assertEqual(list(grp), [4])

    def test_statistics_results(self):
        import statistics
        from fractions import Fraction

        for i in range(50):
            self.assertEqual(statistics.mean(range(40)), 19.5)
            self.assertEqual(statistics.mean([1, 2, 3, 4, 4]), 2.8)
            self.assertEqual(statistics.mean([Fraction(1, 3), 1]), Fraction(2, 3))
            self.assertEqual(statistics.fmean([1, 2.5]), 1.75)


class LS(list):
    pass


class SS(str):
    pass


class DS(dict):
    pass


class BuiltinSubclassMethodTests(unittest.TestCase):
    def test_list_subclass_methods(self):
        def run():
            out = None
            for i in range(N):
                l = LS()
                l.append(i)
                l.append("x")
                c = l.copy()
                l.reverse()
                p = l.pop()
                out = (l, c, p, type(c))
            return out

        l, c, p, tc = run()
        self.assertEqual(l, ["x"])
        self.assertEqual(c, [N - 1, "x"])
        self.assertEqual(p, N - 1)
        self.assertIs(tc, list)
        self.assertIs(type(l), LS)

    def test_pop_empty_raises(self):
        l = LS()
        for i in range(50):
            with self.assertRaises(IndexError):
                l.pop()

    def test_str_and_dict_subclasses(self):
        def run():
            out = None
            s = SS("AbC1")
            d = DS(a=1, b=2)
            for i in range(N):
                out = (s.lower(), s.upper(), s.isdigit(), s.isalpha(),
                       list(d.keys()), list(d.values()), list(d.items()))
            return out

        self.assertEqual(run(), ("abc1", "ABC1", False, False,
                                 ["a", "b"], [1, 2], [("a", 1), ("b", 2)]))

    def test_shadowing_and_overrides(self):
        class Over(list):
            def append(self, x):
                list.append(self, x * 2)

        l = LS()
        o = Over()
        for i in range(N):
            if i == N // 2:
                l.append = lambda x: None
            l.append(1)
            o.append(1)
        self.assertEqual(len(l), N // 2)
        self.assertEqual(o, [2] * N)

    def test_foreign_receiver_raises(self):
        class Odd(dict):
            append = list.append

        d = Odd()
        for i in range(50):
            with self.assertRaises(TypeError):
                d.append(1)


class K:
    calls = 0

    def __init__(self, v):
        self.v = v

    def __hash__(self):
        K.calls += 1
        return hash(self.v)

    def __eq__(self, o):
        return isinstance(o, K) and o.v == self.v


class DictSubclassGetTests(unittest.TestCase):
    def test_get_paths(self):
        import collections

        c = collections.Counter("abracadabra")
        d = DS(a=1, b=2)
        k = K(3)
        d[k] = "k"

        def run():
            out = None
            for i in range(N):
                out = (c.get("a"), c.get("z"), c.get("z", 0), d.get("b"),
                       d.get("q", -1), d.get(1.0), d.get(K(3)), d.get(k, 9))
            return out

        K.calls = 0
        self.assertEqual(run(), (5, None, 0, 2, -1, None, "k", "k"))
        self.assertGreaterEqual(K.calls, 2 * N)

    def test_unhashable_and_overrides(self):
        class G(dict):
            def __getitem__(self, k):
                return "over"

        g = G(a=1)
        d = DS()
        for i in range(50):
            self.assertEqual(g.get("a"), 1)
            with self.assertRaises(TypeError):
                d.get([])
            with self.assertRaises(TypeError):
                d.get()


if __name__ == "__main__":
    unittest.main()
