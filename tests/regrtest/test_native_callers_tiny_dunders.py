"""Python __hash__, __eq__ and __lt__ called from native code.

set(), dict probes, `x in list`, sorted() and min() call a class's
dunders without a frame when they evaluate as pure leaves: a field read,
two fields compared, or a builtin over a field. The results, the
fallbacks (another answer than a bool or an int, a nested instance, a
replaced method) and the counts must match the framed calls'.
"""

import unittest


class Key:
    __slots__ = ("v",)

    def __init__(self, v):
        self.v = v

    def __eq__(self, other):
        return self.v == other.v

    def __hash__(self):
        return hash(self.v)

    def __lt__(self, other):
        return self.v < other.v


class Plain:
    def __init__(self, v):
        self.v = v

    def __eq__(self, other):
        return self.v == other.v

    def __hash__(self):
        return self.v


class Wrap:
    def __init__(self, inner):
        self.inner = inner

    def __eq__(self, other):
        return self.inner == other.inner

    def __hash__(self):
        return hash(self.inner)


class Maybe:
    def __init__(self, v):
        self.v = v

    def __eq__(self, other):
        if not isinstance(other, Maybe):
            return NotImplemented
        return self.v == other.v

    def __hash__(self):
        return hash(self.v)


class Other:
    def __init__(self, v):
        self.v = v


class NativeCallerTinyDunderTest(unittest.TestCase):
    def test_set_of_slotted_keys(self):
        keys = [Key(i % 7) for i in range(400)]
        for _ in range(5):
            s = set(keys)
            self.assertEqual(sorted(k.v for k in s), list(range(7)))

    def test_hash_minus_one(self):
        items = [Plain(-1), Plain(-2), Plain(3)]
        for _ in range(300):
            self.assertEqual(hash(items[0]), -2)
            self.assertEqual(len(set(items)), 3)
        self.assertEqual({Plain(-1): "a"}[Plain(-1)], "a")

    def test_big_hash(self):
        p = Plain(1 << 70)
        for _ in range(300):
            self.assertEqual(hash(p), hash(1 << 70))
            self.assertIn(p, {p})

    def test_nested_instances(self):
        ws = [Wrap(Key(i % 5)) for i in range(300)]
        for _ in range(3):
            self.assertEqual(len(set(ws)), 5)
            self.assertIn(Wrap(Key(4)), ws)
            self.assertNotIn(Wrap(Key(9)), ws)

    def test_not_implemented(self):
        ms = [Maybe(i) for i in range(50)]
        for _ in range(300):
            self.assertIn(Maybe(30), ms)
            self.assertNotIn(Other(30), ms)

    def test_contains_counts_calls(self):
        calls = []

        class Counted:
            def __init__(self, v):
                self.v = v

            def __eq__(self, other):
                calls.append(1)
                return self.v == other.v

        xs = [Counted(i) for i in range(10)]
        for _ in range(100):
            self.assertIn(Counted(6), xs)
        # CPython compares element by element until the first match.
        self.assertEqual(len(calls), 700)

    def test_sorted_and_min(self):
        keys = [Key((i * 37) % 101) for i in range(101)]
        for _ in range(50):
            out = sorted(keys)
            self.assertEqual([k.v for k in out], list(range(101)))
            self.assertEqual(min(keys).v, 0)
            self.assertEqual(max(keys).v, 100)

    def test_method_replaced_mid_loop(self):
        class Box:
            def __init__(self, v):
                self.v = v

            def __eq__(self, other):
                return self.v == other.v

            def __hash__(self):
                return hash(self.v)

        boxes = [Box(i % 3) for i in range(30)]
        for i in range(300):
            if i == 150:
                Box.__eq__ = lambda self, other: True
                Box.__hash__ = lambda self: 0
            n = len(set(boxes))
            self.assertEqual(n, 3 if i < 150 else 1)

    def test_comparison_raises(self):
        class Bad:
            def __init__(self, v):
                self.v = v

            def __eq__(self, other):
                return self.v == other.w

            def __hash__(self):
                return 1

        xs = [Bad(i) for i in range(5)]
        for _ in range(300):
            with self.assertRaises(AttributeError):
                set(xs)
            with self.assertRaises(AttributeError):
                Bad(3) in xs


if __name__ == "__main__":
    unittest.main()
