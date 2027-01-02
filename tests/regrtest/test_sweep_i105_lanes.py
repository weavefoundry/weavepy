"""Lanes found by the i103 sweep: `set()` of instances with Python `__hash__`
and `__eq__`, `range()` of machine ints, `list.extend` of a range or a
generator, a comprehension inside a loop (tier 2's back-edge consultations),
`str.split` with a maxsplit, `ljust` and `rjust`, `str.join` of a generator,
and `random.choice`, `random.shuffle` and `ChainMap` lookups under plain
views."""

import unittest

N = 300


class Key:
    def __init__(self, x):
        self.x = x

    def __eq__(self, o):
        return isinstance(o, Key) and self.x == o.x

    def __hash__(self):
        return hash(self.x)


class Collide:
    def __init__(self, x):
        self.x = x

    def __eq__(self, o):
        return isinstance(o, Collide) and self.x == o.x

    def __hash__(self):
        return 1


class RaisingEq:
    def __eq__(self, o):
        raise ValueError("eq")

    def __hash__(self):
        return 7


class SetOfInstancesTests(unittest.TestCase):
    def test_distinct_and_equal_keys(self):
        ks = [Key(i) for i in range(5)] + [Key(2), Key(4)]
        for _ in range(N):
            s = set(ks)
            self.assertEqual(len(s), 5)
            self.assertEqual(sorted(k.x for k in s), [0, 1, 2, 3, 4])
            self.assertIn(Key(3), s)
            # The first of two equal keys stays.
            self.assertTrue(any(k is ks[2] for k in s))

    def test_colliding_hashes(self):
        cs = [Collide(i % 3) for i in range(9)]
        for _ in range(N):
            s = set(cs)
            self.assertEqual(sorted(c.x for c in s), [0, 1, 2])
            self.assertEqual(len(frozenset(cs)), 3)

    def test_same_object_twice(self):
        k = Key(1)
        for _ in range(N):
            self.assertEqual(len(set([k, k, Key(1)])), 1)

    def test_raising_eq_propagates(self):
        for _ in range(N // 10):
            with self.assertRaises(ValueError):
                set([RaisingEq(), RaisingEq()])
            self.assertEqual(len(set([RaisingEq()])), 1)

    def test_unhashable_instance(self):
        class NoHash:
            def __eq__(self, o):
                return True

        for _ in range(N // 10):
            with self.assertRaises(TypeError):
                set([Key(1), NoHash()])

    def test_hash_minus_one(self):
        class M:
            def __hash__(self):
                return -1

        for _ in range(N):
            m = M()
            self.assertEqual(hash(m), -2)
            self.assertEqual(len(set([m, m])), 1)


class RangeTests(unittest.TestCase):
    def test_small_ranges(self):
        for _ in range(N):
            self.assertEqual(list(range(5)), [0, 1, 2, 3, 4])
            self.assertEqual(list(range(2, 9, 3)), [2, 5, 8])
            self.assertEqual(list(range(5, 0, -2)), [5, 3, 1])
            self.assertEqual(list(range(-3)), [])
            self.assertEqual(len(range(2 ** 62, 2 ** 63 + 5)), 2 ** 62 + 5)
            self.assertEqual(range(True), range(1))
            with self.assertRaises(ValueError):
                range(1, 2, 0)
            with self.assertRaises(TypeError):
                range(1.0)

    def test_comprehension_in_loop(self):
        total = 0
        for i in range(N * 20):
            xs = [j for j in range(5)]
            total += xs[-1]
        self.assertEqual(total, 4 * N * 20)
        rows = [[i * j for j in range(4)] for i in range(N)]
        self.assertEqual(rows[3], [0, 3, 6, 9])


class ExtendTests(unittest.TestCase):
    def test_extend_range(self):
        for _ in range(N):
            xs = [9]
            xs.extend(range(4))
            xs.extend(range(10, 4, -3))
            xs.extend(range(0))
            xs.extend(range(2 ** 63 - 2, 2 ** 63 + 1))
            self.assertEqual(xs, [9, 0, 1, 2, 3, 10, 7, 2 ** 63 - 2, 2 ** 63 - 1, 2 ** 63])
            ys = []
            ys += range(3)
            self.assertEqual(ys, [0, 1, 2])

    def test_extend_gen(self):
        for _ in range(N):
            xs = []
            xs.extend(j * 2 for j in range(5))
            self.assertEqual(xs, [0, 2, 4, 6, 8])
            xs.extend(c for c in "ab")
            self.assertEqual(xs[-2:], ["a", "b"])

    def test_extend_gen_sees_growth(self):
        def g(xs):
            for i in range(3):
                yield len(xs)

        for _ in range(N):
            xs = [0]
            xs.extend(g(xs))
            self.assertEqual(xs, [0, 1, 2, 3])

    def test_extend_simple_gen_sees_growth(self):
        r = (0, 1, 2)
        for _ in range(N):
            xs = [1]
            xs.extend(xs[-1] + j for j in r)
            self.assertEqual(xs, [1, 1, 2, 4])

    def test_extend_simple_gen_raises_midway(self):
        r = (1, 2, 0, 4)
        for _ in range(N):
            xs = []
            with self.assertRaises(ZeroDivisionError):
                xs.extend(8 // j for j in r)
            self.assertEqual(xs, [8, 4])

    def test_extend_started_gen(self):
        for _ in range(N):
            g = (j for j in range(4))
            next(g)
            xs = []
            xs.extend(g)
            self.assertEqual(xs, [1, 2, 3])
            xs.extend(g)
            self.assertEqual(xs, [1, 2, 3])

    def test_extend_gen_raises_midway(self):
        def g():
            yield 1
            yield 2
            raise KeyError("k")

        for _ in range(N):
            xs = []
            with self.assertRaises(KeyError):
                xs.extend(g())
            self.assertEqual(xs, [1, 2])

    def test_extend_gen_with_calls(self):
        for _ in range(N):
            xs = []
            xs.extend(str(j) for j in range(3))
            self.assertEqual(xs, ["0", "1", "2"])


class StrLaneTests(unittest.TestCase):
    def test_split_maxsplit(self):
        s = "a=b=c"
        for _ in range(N):
            self.assertEqual(s.split("=", 1), ["a", "b=c"])
            self.assertEqual(s.split("=", 0), ["a=b=c"])
            self.assertEqual(s.split("=", -1), ["a", "b", "c"])
            self.assertEqual(s.split("=", 5), ["a", "b", "c"])
            self.assertEqual(s.split("==", 1), ["a=b=c"])
            self.assertIs(s.split("x", 1)[0], s)
            self.assertEqual("\u00e9=\u00fc=z".split("=", 1), ["\u00e9", "\u00fc=z"])
            self.assertEqual(s.split("=", True), ["a", "b=c"])
            with self.assertRaises(ValueError):
                s.split("", 1)
            with self.assertRaises(TypeError):
                s.split("=", "1")
            with self.assertRaises(TypeError):
                s.split("=", 1.0)

    def test_ljust_rjust(self):
        for _ in range(N):
            self.assertEqual("ab".ljust(5), "ab   ")
            self.assertEqual("ab".rjust(5), "   ab")
            self.assertEqual("ab".ljust(1), "ab")
            self.assertEqual("ab".ljust(-3), "ab")
            self.assertEqual("".rjust(3), "   ")
            self.assertEqual("\u00e9".ljust(3), "\u00e9  ")
            self.assertEqual("\u00e9".rjust(3), "  \u00e9")
            self.assertEqual(len("x".ljust(64)), 64)
            self.assertEqual("x".rjust(65), " " * 64 + "x")
            self.assertEqual("x".ljust(200)[:2], "x ")
            self.assertEqual("ab".ljust(5, "*"), "ab***")
            s = "abc"
            self.assertIs(s.ljust(3), s)
            self.assertEqual("ab".ljust(True), "ab")
            with self.assertRaises(TypeError):
                "ab".ljust("5")

    def test_join_genexpr(self):
        xs = ["a", "bb", "ccc"]
        for _ in range(N):
            self.assertEqual(" | ".join(x.ljust(4) for x in xs),
                             "a    | bb   | ccc ")
            self.assertEqual("".join(c for c in "abc"), "abc")
            self.assertEqual(",".join(x for x in ()), "")
            with self.assertRaises(TypeError):
                ",".join(i for i in range(3))

    def test_join_genexpr_raises(self):
        def g():
            yield "a"
            raise KeyError("k")

        for _ in range(N):
            with self.assertRaises(KeyError):
                "-".join(g())

    def test_join_str_subclass_receiver(self):
        class S(str):
            pass

        for _ in range(N):
            self.assertEqual(S(",").join(str(i) for i in range(3)), "0,1,2")


class RandomChainMapViewTests(unittest.TestCase):
    def test_choice_shuffle_reproducible(self):
        import random
        for _ in range(N // 10):
            r1, r2 = random.Random(7), random.Random(7)
            xs = list(range(20))
            ys = list(range(20))
            r1.shuffle(xs)
            r2.shuffle(ys)
            self.assertEqual(xs, ys)
            self.assertEqual(sorted(xs), list(range(20)))
            self.assertEqual([r1.choice(xs) for _ in range(5)],
                             [r2.choice(ys) for _ in range(5)])
            self.assertIn(r1.choice("abc"), "abc")
            with self.assertRaises(IndexError):
                r1.choice([])

    def test_chainmap_lookup(self):
        import collections
        a = {"x": 1}
        b = {"x": 2, "y": 3}
        cm = collections.ChainMap(a, b)
        for _ in range(N):
            self.assertEqual(cm["x"], 1)
            self.assertEqual(cm["y"], 3)
            with self.assertRaises(KeyError):
                cm["z"]
            self.assertEqual(cm.get("z", 0), 0)
        a["y"] = 9
        self.assertEqual(cm["y"], 9)


if __name__ == "__main__":
    unittest.main()
