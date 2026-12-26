"""Set displays of instances whose classes define __hash__ and __eq__.

Compiled code builds `{a, b, a}` in place when each item's hash (and the
equality of two items with equal hashes) evaluates without a frame. These
tests check that the result, the item kept among equal ones, the errors
and the releases match the general path's.
"""

import enum
import gc
import unittest

N = 3000


class A:
    __slots__ = ("x",)

    def __init__(self, x):
        self.x = x

    def __eq__(self, o):
        return isinstance(o, A) and self.x == o.x

    def __hash__(self):
        return hash(self.x)

    def __repr__(self):
        return "A(%r)" % (self.x,)


class Loose:
    def __init__(self, x):
        self.x = x

    def __eq__(self, o):
        return self.x == o

    def __hash__(self):
        return hash(self.x)


class Color(enum.IntEnum):
    RED = 1
    GREEN = 2


def loop(f, n=N):
    out = None
    for _ in range(n):
        out = f()
    return out


class SetDisplayTests(unittest.TestCase):
    def test_duplicates_by_identity(self):
        a1, a2 = A(1), A(2)
        s = loop(lambda: {a1, a2, a1})
        self.assertEqual(len(s), 2)
        self.assertTrue(any(x is a1 for x in s))
        self.assertTrue(any(x is a2 for x in s))

    def test_duplicates_by_equality_keep_first(self):
        first = A(1)

        def f():
            return {first, A(2), A(1)}

        s = loop(f)
        self.assertEqual(len(s), 2)
        kept = [x for x in s if x.x == 1]
        self.assertIs(kept[0], first)

    def test_equal_hash_not_equal(self):
        class H:
            def __init__(self, x):
                self.x = x

            def __eq__(self, o):
                return isinstance(o, H) and self.x == o.x

            def __hash__(self):
                return 7

        a, b, c = H(1), H(2), H(1)
        s = loop(lambda: {a, b, c})
        self.assertEqual(sorted(x.x for x in s), [1, 2])
        self.assertTrue(any(x is a for x in s))

    def test_mixed_native_and_instance(self):
        a = A(1)
        s = loop(lambda: {a, 1, "x", 2.5, None, True})
        self.assertEqual(len(s), 5)
        self.assertIn(1, s)
        self.assertIn(a, s)

    def test_instance_equal_to_native(self):
        lo = Loose(1)
        s = loop(lambda: {1, lo})
        self.assertEqual(len(s), 1)
        self.assertEqual(list(s), [1])
        s = loop(lambda: {lo, 1})
        self.assertEqual(len(s), 1)
        self.assertIs(list(s)[0], lo)

    def test_int_enum_members(self):
        s = loop(lambda: {Color.RED, 1, Color.GREEN})
        self.assertEqual(len(s), 2)
        self.assertIs([x for x in s if x == 1][0], Color.RED)

    def test_lookups_after_build(self):
        a1, a2 = A(1), A(2)
        s = loop(lambda: {a1, a2})
        self.assertIn(A(1), s)
        self.assertNotIn(A(3), s)
        s.discard(A(2))
        self.assertEqual(s, {a1})

    def test_unhashable_raises(self):
        class U:
            __hash__ = None

        u = U()

        def f():
            return {A(1), u}

        loop(lambda: {A(1), A(2)})
        with self.assertRaises(TypeError):
            f()

    def test_hash_raises(self):
        class Bad:
            def __hash__(self):
                raise ValueError("no hash")

        b = Bad()
        a = A(1)
        calls = []

        def f(x):
            calls.append(1)
            return {a, x}

        for _ in range(N):
            f(a)
        with self.assertRaises(ValueError):
            f(b)

    def test_eq_raises(self):
        class E:
            def __init__(self, raise_eq):
                self.raise_eq = raise_eq

            def __eq__(self, o):
                if self.raise_eq:
                    raise KeyError("eq")
                return self is o

            def __hash__(self):
                return 3

        ok1, ok2 = E(False), E(False)
        loop(lambda: {ok1, ok2})
        bad = E(True)
        with self.assertRaises(KeyError):
            {bad, ok1}

    def test_eq_result_truth(self):
        class T:
            def __eq__(self, o):
                return "yes"

            def __hash__(self):
                return 5

        a, b = T(), T()
        s = loop(lambda: {a, b})
        self.assertEqual(len(s), 1)
        self.assertIs(list(s)[0], a)

    def test_dropped_duplicate_finalizes(self):
        log = []

        class D:
            def __init__(self, x):
                self.x = x

            def __eq__(self, o):
                return isinstance(o, D) and self.x == o.x

            def __hash__(self):
                return hash(self.x)

            def __del__(self):
                log.append(self.x)

        keep = D(1)

        def f():
            return {keep, D(1)}

        for _ in range(N):
            s = f()
        del s
        gc.collect()
        self.assertEqual(len(log), N)
        self.assertEqual(set(log), {1})

    def test_hash_changes_with_state(self):
        a = A(1)
        b = A(2)
        loop(lambda: {a, b})
        b.x = 1
        s = {a, b}
        self.assertEqual(len(s), 1)
        b.x = 2
        self.assertEqual(len(loop(lambda: {a, b}, 10)), 2)

    def test_eq_argument_order(self):
        # A hashed container calls the stored key's __eq__ with the new
        # key as its argument.
        calls = []

        class E:
            def __init__(self, n):
                self.n = n

            def __eq__(self, o):
                calls.append((self.n, o.n))
                return False

            def __hash__(self):
                return 3

        a, b = E("a"), E("b")
        ops = [
            lambda: {a, b},
            lambda: {a}.add(b),
            lambda: {a: 1, b: 2},
            lambda: b in {a},
            lambda: set([a, b]),
            lambda: dict.fromkeys([a, b]),
            lambda: {a: 1}.get(b),
            lambda: frozenset([a, b]),
        ]
        for op in ops:
            for _ in range(N // 10):
                del calls[:]
                op()
                self.assertEqual(calls, [("a", "b")])

    def test_many_items(self):
        items = [A(i % 5) for i in range(12)]
        s = loop(
            lambda: {
                items[0], items[1], items[2], items[3], items[4], items[5],
                items[6], items[7], items[8], items[9], items[10], items[11],
            }
        )
        self.assertEqual(sorted(x.x for x in s), [0, 1, 2, 3, 4])
        s = loop(lambda: {items[0], items[1], items[5], items[6], items[2]})
        self.assertEqual(sorted(x.x for x in s), [0, 1, 2])
        self.assertTrue(any(x is items[0] for x in s))


if __name__ == "__main__":
    unittest.main()
