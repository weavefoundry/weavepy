"""Dict reads and stores keyed by instances with Python hash and equality.

`d.get(k)` and `d[k] = v` of an instance whose class defines `__hash__`
and `__eq__` hash the key once and settle on the stored key equal to it.
These loops run long enough to be compiled and check which key stays,
what a store replaces, how often the methods run, and what happens when
they raise, change the dict, or stop being simple.
"""

import unittest


class Pt:
    __slots__ = ("x", "y")

    def __init__(self, x, y):
        self.x = x
        self.y = y

    def __eq__(self, other):
        return isinstance(other, Pt) and self.x == other.x and self.y == other.y

    def __hash__(self):
        return hash((self.x, self.y))


class Key:
    def __init__(self, n, tag=None):
        self.n = n
        self.tag = tag

    def __eq__(self, other):
        return self.n == other.n

    def __hash__(self):
        return self.n


def tally(keys):
    d = {}
    for k in keys:
        d[k] = d.get(k, 0) + 1
    return d


def store_all(d, keys, base):
    for i in range(len(keys)):
        d[keys[i]] = base + i
    return d


def get_all(d, keys, default):
    out = []
    for k in keys:
        out.append(d.get(k, default))
    return out


def get_plain(d, keys):
    out = []
    for k in keys:
        out.append(d.get(k))
    return out


class EqualKeys(unittest.TestCase):
    def test_tally_counts_equal_points_together(self):
        pts = [Pt(i % 17 - 8, i % 5 - 2) for i in range(4000)]
        d = tally(pts)
        self.assertEqual(len(d), 85)
        self.assertEqual(sum(d.values()), 4000)
        self.assertEqual(d[Pt(-8, -2)], sum(1 for p in pts if p == Pt(-8, -2)))
        self.assertTrue(all(any(k is p for p in pts[:85]) for k in d))

    def test_first_key_stays(self):
        keys = [Key(i % 50, tag=i) for i in range(3000)]
        d = store_all({}, keys, 0)
        self.assertEqual(len(d), 50)
        self.assertEqual(sorted(k.tag for k in d), list(range(50)))
        self.assertEqual(sorted(d.values()), list(range(2950, 3000)))

    def test_get_with_and_without_default(self):
        keys = [Key(i % 40) for i in range(3000)]
        d = {Key(n): n * 2 for n in range(0, 40, 2)}
        got = get_all(d, keys, -1)
        want = [(i % 40) * 2 if i % 2 == 0 else -1 for i in range(3000)]
        self.assertEqual(got, want)
        plain = get_plain(d, keys)
        self.assertEqual(plain, [None if v == -1 else v for v in got])

    def test_replaced_values_are_released_in_order(self):
        log = []

        class Tracked:
            def __init__(self, n):
                self.n = n

            def __del__(self):
                log.append(self.n)

        def run(d, keys):
            for i in range(len(keys)):
                d[keys[i]] = Tracked(i)
                if len(log) != max(0, i - 9):
                    return ("late", i, len(log))
            return "ok"

        keys = [Key(i % 10) for i in range(2500)]
        d = {}
        self.assertEqual(run(d, keys), "ok")
        self.assertEqual(log, list(range(2490)))
        d.clear()
        self.assertEqual(len(log), 2500)

    def test_dict_subclass_and_defaultdict(self):
        import collections

        class Table(dict):
            pass

        keys = [Pt(i % 9, i % 4) for i in range(3000)]
        t = store_all(Table(), keys, 100)
        self.assertEqual(len(t), 36)
        dd = collections.defaultdict(int)
        for k in keys:
            dd[k] += 1
        self.assertEqual(sum(dd.values()), 3000)
        self.assertEqual(len(dd), 36)
        self.assertEqual(get_all(t, keys[:5], None), [t[k] for k in keys[:5]])


class CallCounts(unittest.TestCase):
    def test_hash_runs_once_a_store_and_once_a_get(self):
        calls = {"hash": 0, "eq": 0}

        class Counted:
            def __init__(self, n):
                self.n = n

            def __eq__(self, other):
                calls["eq"] += 1
                return self.n == other.n

            def __hash__(self):
                calls["hash"] += 1
                return self.n

        keys = [Counted(i % 20) for i in range(2000)]
        d = store_all({}, keys, 0)
        self.assertEqual(calls["hash"], 2000)
        self.assertEqual(calls["eq"], 1980)
        calls["hash"] = calls["eq"] = 0
        got = get_all(d, keys, None)
        self.assertEqual(calls["hash"], 2000)
        self.assertEqual(calls["eq"], 1980)
        self.assertEqual(got[:3], [1980, 1981, 1982])


class Raising(unittest.TestCase):
    def test_hash_raises_after_warm_up(self):
        class Fussy:
            limit = 10**9

            def __init__(self, n):
                self.n = n

            def __eq__(self, other):
                return self.n == other.n

            def __hash__(self):
                if self.n > Fussy.limit:
                    raise ValueError("no hash for %d" % self.n)
                return self.n

        keys = [Fussy(i % 30) for i in range(3000)]
        d = store_all({}, keys, 0)
        self.assertEqual(len(d), 30)
        Fussy.limit = 20
        with self.assertRaises(ValueError) as caught:
            store_all(d, keys, 0)
        self.assertEqual(str(caught.exception), "no hash for 21")
        with self.assertRaises(ValueError):
            get_all(d, keys, None)
        self.assertEqual(d[keys[20]], 20)

    def test_eq_raises_after_warm_up(self):
        class Touchy:
            armed = False

            def __init__(self, n):
                self.n = n

            def __eq__(self, other):
                if Touchy.armed and self.n == 7:
                    raise KeyError("seven")
                return self.n == other.n

            def __hash__(self):
                return self.n

        keys = [Touchy(i % 30) for i in range(3000)]
        d = store_all({}, keys, 0)
        Touchy.armed = True
        with self.assertRaises(KeyError):
            get_all(d, keys, None)
        with self.assertRaises(KeyError):
            store_all(d, keys, 5)
        # (The key stored first is found as itself; the next one equal to
        # it, thirty stores on, is the first the method compares.)
        self.assertEqual(d[keys[6]], 5 + 36)
        self.assertEqual(d[keys[7]], 5 + 7)

    def test_eq_that_changes_the_dict(self):
        class Sly:
            target = None

            def __init__(self, n):
                self.n = n

            def __eq__(self, other):
                if Sly.target is not None:
                    Sly.target.clear()
                return self.n == other.n

            def __hash__(self):
                return self.n

        keys = [Sly(i % 30) for i in range(3000)]
        d = store_all({}, keys, 0)
        self.assertEqual(len(d), 30)
        Sly.target = d
        self.assertEqual(d.get(Sly(3), "gone"), "gone")
        self.assertEqual(len(d), 0)
        Sly.target = None
        store_all(d, keys, 0)
        self.assertEqual(len(d), 30)


class ChangingClasses(unittest.TestCase):
    def test_eq_replaced_after_warm_up(self):
        class Loose:
            def __init__(self, n):
                self.n = n

            def __eq__(self, other):
                return self.n == other.n

            def __hash__(self):
                return self.n % 8

        keys = [Loose(i % 64) for i in range(3200)]
        d = tally(keys)
        self.assertEqual(len(d), 64)
        self.assertEqual(set(d.values()), {50})
        Loose.__eq__ = lambda self, other: self.n % 8 == other.n % 8
        d2 = tally(keys)
        self.assertEqual(len(d2), 8)
        self.assertEqual(set(d2.values()), {400})
        self.assertEqual(get_all(d2, keys[:16], 0), [400] * 16)

    def test_hash_replaced_after_warm_up(self):
        class Shifty:
            def __init__(self, n):
                self.n = n

            def __eq__(self, other):
                return self.n == other.n

            def __hash__(self):
                return self.n

        keys = [Shifty(i % 25) for i in range(2500)]
        d = store_all({}, keys, 0)
        self.assertEqual(get_all(d, keys[:3], None), [2475, 2476, 2477])
        Shifty.__hash__ = lambda self: self.n + 1000
        self.assertEqual(get_all(d, keys[:3], None), [None, None, None])
        store_all(d, keys, 0)
        self.assertEqual(len(d), 50)

    def test_mixed_key_kinds_in_one_loop(self):
        keys = []
        for i in range(3000):
            n = i % 5
            keys.append((Pt(n, 1), Key(n), n, "k%d" % n, (n, 2))[n])
        d = tally(keys)
        self.assertEqual(sum(d.values()), 3000)
        self.assertEqual(d[Pt(0, 1)], 600)
        self.assertEqual(d[2], 600)
        self.assertEqual(d["k3"], 600)
        self.assertEqual(d[(4, 2)], 600)
        self.assertEqual(d.get(Key(1)), 600)

    def test_int_equal_to_instance_key(self):
        class AsInt:
            def __init__(self, n):
                self.n = n

            def __eq__(self, other):
                return self.n == (other.n if isinstance(other, AsInt) else other)

            def __hash__(self):
                return hash(self.n)

        keys = [AsInt(i % 12) for i in range(2400)]
        d = {n: "int" for n in range(6)}
        store_all(d, keys, 0)
        self.assertEqual(len(d), 12)
        ints = sorted(k for k in d if isinstance(k, int))
        self.assertEqual(ints, [0, 1, 2, 3, 4, 5])
        self.assertEqual(d[3], 2400 - 12 + 3)
        self.assertEqual(get_all(d, keys[:2], None), [2388, 2389])


if __name__ == "__main__":
    unittest.main()
