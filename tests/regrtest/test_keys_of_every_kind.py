"""Sets and dicts keyed by every kind of value that can be hashed."""

import unittest

BIG = 2 ** 70

KEYS = [
    0, 7, -1, 1.5, float("inf"), BIG, -BIG, 3 + 4j, "a", "\u00e9", "\ud800",
    b"a", None, True, (1, "a"), (1, (2, None)), (BIG, 1.5), frozenset([1, 2]),
    range(4), range(0), range(5, 6), range(0, 10, 3), range(BIG),
    range(10, 0, -3), slice(1, 2), slice(None, 5, -1), slice("a", None),
    len, int, KeyError, [].append.__self__.__class__,
]


def found(key, d, s):
    d = dict(d)
    s = set(s)
    return key in d, key in s, d.get(key), d[key]


def kept(key):
    s = set()
    s.add(key)
    s.add(key)
    d = {}
    d[key] = 1
    d[key] = 2
    return s, d, {key}, {key: 2}, d.setdefault(key, 3), d.pop(key), d


class KeyTests(unittest.TestCase):
    def test_every_key(self):
        keys = list(dict.fromkeys(KEYS))
        d = {k: i for i, k in enumerate(keys)}
        s = set(keys)
        self.assertEqual(len(d), len(s))
        for _ in range(60):
            for i, k in enumerate(keys):
                self.assertEqual(found(k, d, s), (True, True, i, i))
                got = kept(k)
                self.assertEqual(got, ({k}, {}, {k}, {k: 2}, 2, 2, {}))
                self.assertIs(next(iter(got[0])), k)

    def test_equal_keys_of_other_kinds(self):
        pairs = [
            (BIG, float(BIG)), (1, True), (0, 0.0), (1, 1 + 0j),
            (1.5, 1.5 + 0j),
            (range(0), range(3, 3)), (range(5, 6), range(5, 7, 2)),
            (range(0, 10, 3), range(0, 12, 3)), ((1, 2.0), (True, 2)),
            (slice(1, 2), slice(True, 2.0)),
            (frozenset([1]), frozenset([1.0])),
        ]

        def store(a, b):
            d = {a: "first"}
            d[b] = "second"
            s = {a}
            s.add(b)
            return d, s, b in s, d.get(b), {a: 1, b: 2}, {a, b}

        for _ in range(300):
            for a, b in pairs:
                self.assertEqual(hash(a), hash(b))
                d, s, inside, value, shown, both = store(a, b)
                self.assertEqual(len(d), 1)
                self.assertEqual(len(s), 1)
                self.assertTrue(inside)
                self.assertEqual(value, "second")
                self.assertIs(next(iter(d)), a)
                self.assertEqual(list(shown.values()), [2])
                self.assertIs(next(iter(shown)), a)
                self.assertEqual(len(both), 1)

    def test_range_hashes(self):
        big = 2 ** 62
        ranges = [range(0), range(4), range(1, 2), range(-3, 9, 4),
                  range(9, -3, -4), range(big, -big, -big), range(-5, -9),
                  range(-2 * big, 2 * big - 1),
                  range(2 * big - 1, -2 * big, -1),
                  range(0, 2 * big - 1, 2 * big - 1), range(3, 4, -1)]
        for _ in range(100):
            for r in ranges:
                sign = 1 if r.step > 0 else -1
                n = max(0, (r.stop - r.start + r.step - sign) // r.step)
                first = r.start if n else None
                step = r.step if n > 1 else None
                self.assertEqual(hash(r), hash((n, first, step)))

    def test_keys_that_cannot_be_hashed(self):
        def add(k):
            {1}.add(k)

        def put(k):
            {1: 2}[k] = 3

        def has(k):
            return k in {1}

        def get(k):
            return {1: 2}.get(k)

        bad = [[], {}, bytearray(), ([],), slice([], 1), slice(1, {})]
        for _ in range(100):
            for k in bad:
                for f in add, put, has, get:
                    with self.assertRaisesRegex(TypeError, "unhashable"):
                        f(k)

    def test_nan(self):
        nan = float("nan")
        other = float("nan")
        for _ in range(300):
            s = {nan}
            s.add(nan)
            s.add(other)
            self.assertEqual(len(s), 2)
            s = {complex(nan, 0)}
            s.add(complex(nan, 0))
            self.assertEqual(len(s), 2)
            s = {(nan,)}
            s.add((nan,))
            s.add((other,))
            self.assertEqual(len(s), 2)


if __name__ == "__main__":
    unittest.main()
