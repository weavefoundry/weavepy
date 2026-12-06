"""Lanes found by the i101 sweep's second pass: `{**a, **b}`, `a | b` and
`==` over plain dicts and lists, `bytearray` and `frozenset` method sites, and
`str.splitlines`."""

import unittest

N = 300


class DictStarMergeTests(unittest.TestCase):
    def test_two_merges(self):
        a = {"a": 1, "b": 2}
        b = {"c": 3}
        for _ in range(N):
            m = {**a, **b}
            self.assertEqual(m, {"a": 1, "b": 2, "c": 3})
            self.assertEqual(list(m), ["a", "b", "c"])
            m["d"] = 4
            self.assertEqual(a, {"a": 1, "b": 2})
            self.assertEqual(b, {"c": 3})

    def test_overlap_later_wins_in_first_place(self):
        a = {"x": 1, "y": 2}
        b = {"y": 20, "z": 30}
        for _ in range(N):
            m = {**a, **b}
            self.assertEqual(list(m.items()), [("x", 1), ("y", 20), ("z", 30)])
            m = {**b, **a}
            self.assertEqual(list(m.items()), [("y", 2), ("z", 30), ("x", 1)])

    def test_many_sources_and_growth(self):
        parts = [{"k%d_%d" % (i, j): j for j in range(i)} for i in range(8)]
        want = {}
        for p in parts:
            want.update(p)
        for _ in range(N):
            m = {**parts[0], **parts[1], **parts[2], **parts[3],
                 **parts[4], **parts[5], **parts[6], **parts[7]}
            self.assertEqual(m, want)
            self.assertEqual(list(m), list(want))
            m = {**parts[2]}
            for i in range(40):
                m["n%d" % i] = i
            self.assertEqual(len(m), 42)
            self.assertEqual(m["n39"], 39)
            self.assertEqual(m["k2_1"], 1)

    def test_large_tables(self):
        a = {"a%d" % i: i for i in range(50)}
        b = {"b%d" % i: i for i in range(50)}
        b["a7"] = -7
        for _ in range(N // 10):
            m = {**a, **b}
            self.assertEqual(len(m), 100)
            self.assertEqual(m["a7"], -7)
            self.assertEqual(list(m)[:3], ["a0", "a1", "a2"])
            self.assertEqual(list(m)[-1], "b49")

    def test_non_str_keys(self):
        for _ in range(N):
            self.assertEqual({**{1: 2}, **{1: 3, 2.0: 4}}, {1: 3, 2: 4})
            self.assertEqual({**{"a": 1}, **{(1,): 2}}, {"a": 1, (1,): 2})

    def test_keyword_splats(self):
        def f(**kw):
            return kw

        a = {"x": 1}
        b = {"y": 2}
        for _ in range(N):
            self.assertEqual(f(**a, **b), {"x": 1, "y": 2})
            with self.assertRaises(TypeError):
                f(**a, **{"x": 5})
            with self.assertRaises(TypeError):
                f(**{1: 2})

    def test_subclass_and_key_hooks(self):
        class D(dict):
            pass

        class K(str):
            def __hash__(self):
                return hash(str(self))

            def __eq__(self, other):
                return str(self) == str(other)

        for _ in range(N):
            m = {**D(a=1), **D(b=2)}
            self.assertIs(type(m), dict)
            self.assertEqual(m, {"a": 1, "b": 2})
            m = {**{"a": 1}, **{K("a"): 2}}
            self.assertEqual(m, {"a": 2})
            self.assertIs(type(next(iter(m))), str)

    def test_same_dict_twice(self):
        a = {"a": 1, "b": 2}
        for _ in range(N):
            self.assertEqual({**a, **a}, a)


class BuiltinMethodSiteTests(unittest.TestCase):
    def test_bytearray_append_loop(self):
        for _ in range(N):
            ba = bytearray()
            for j in range(10):
                ba.append(j)
            self.assertEqual(ba, bytearray(range(10)))
        with self.assertRaises(ValueError):
            bytearray().append(256)
        with self.assertRaises(TypeError):
            bytearray().append("a")

    def test_exported_bytearray_refuses_append(self):
        for _ in range(N):
            ba = bytearray(b"ab")
            m = memoryview(ba)
            with self.assertRaises(BufferError):
                ba.append(1)
            m.release()
            ba.append(99)
            self.assertEqual(ba, bytearray(b"abc"))

    def test_polymorphic_receivers(self):
        def fill(x, n):
            for j in range(n):
                x.append(j)
            return x

        class BA(bytearray):
            def append(self, v):
                bytearray.append(self, v + 1)

        for _ in range(N):
            self.assertEqual(fill(bytearray(), 3), bytearray([0, 1, 2]))
            self.assertEqual(fill([], 3), [0, 1, 2])
            self.assertEqual(fill(BA(), 3), bytearray([1, 2, 3]))
            self.assertEqual(fill(bytearray(), 2), bytearray([0, 1]))

    def test_frozenset_methods(self):
        fs = frozenset([1, 2, 3])
        for _ in range(N):
            self.assertTrue(fs.issubset({1, 2, 3, 4}))
            self.assertEqual(fs.union([4]), {1, 2, 3, 4})
            self.assertFalse(fs.isdisjoint([3]))
            s = {1}
            self.assertTrue(s.issubset(fs))

    def test_bytearray_other_methods(self):
        for _ in range(N):
            ba = bytearray(b"hello")
            ba.extend(b"!!")
            self.assertEqual(ba.count(b"l"), 2)
            self.assertEqual(ba.pop(), ord("!"))
            ba.insert(0, 65)
            self.assertEqual(bytes(ba), b"Ahello!")


class PlainCompareAndUnionTests(unittest.TestCase):
    def test_list_equality(self):
        a = [1, 2, 3, "x"]
        b = [1, 2, 3, "x"]
        for _ in range(N):
            self.assertTrue(a == b)
            self.assertFalse(a != b)
            self.assertTrue(a == a)
            self.assertFalse(a == [1, 2, 3, "y"])
            self.assertFalse(a == [1, 2, 3])
            self.assertTrue([[1, 2], (3,)] == [[1, 2], (3,)])
            self.assertTrue([1, 2] < [1, 3])
            self.assertTrue([1, [2, 3]] > [1, [2]])
            self.assertTrue([1.0, "a"] == [1, "a"])

    def test_list_equality_with_hooks(self):
        calls = []

        class E:
            def __eq__(self, other):
                calls.append(1)
                return True

        for _ in range(N):
            calls.clear()
            self.assertTrue([1, E()] == [1, 5])
            self.assertEqual(calls, [1])

        class L(list):
            def __eq__(self, other):
                return "custom"

        self.assertEqual(L([1]) == [1], "custom")

    def test_dict_union(self):
        a = {"a": 1, "b": 2}
        b = {"c": 3, "a": 10}
        for _ in range(N):
            m = a | b
            self.assertEqual(list(m.items()), [("a", 10), ("b", 2), ("c", 3)])
            self.assertEqual(a, {"a": 1, "b": 2})
            self.assertEqual({1: 2} | {1.0: 3}, {1: 3})
            self.assertEqual(a | {}, a)
            self.assertEqual({} | b, b)
            m = a | b
            m["z"] = 0
            self.assertNotIn("z", a)


class SplitlinesTests(unittest.TestCase):
    def test_splitlines(self):
        many = "\n".join("line%d" % i for i in range(30))
        for _ in range(N):
            self.assertEqual("a\nb\nc\nd".splitlines(), ["a", "b", "c", "d"])
            self.assertEqual("a\r\nb\rc\x0bd\x0c".splitlines(True),
                             ["a\r\n", "b\r", "c\x0b", "d\x0c"])
            self.assertEqual("".splitlines(), [])
            self.assertEqual("\n\n".splitlines(), ["", ""])
            self.assertEqual("x".splitlines(), ["x"])
            lines = many.splitlines()
            self.assertEqual(len(lines), 30)
            self.assertEqual(lines[29], "line29")
            lines.append("more")
            self.assertEqual(len(lines), 31)
            self.assertEqual("é b".splitlines(), ["é", "b"])


if __name__ == "__main__":
    unittest.main()
