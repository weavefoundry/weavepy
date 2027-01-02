"""Lanes found by the i105 method sweep: `bytes.strip`, `upper`, `lower`,
one-byte `replace` and `find` of exact `bytes`, `dict.clear`, list `+`,
a list sliced in the frame JIT's subscript, `==` of two dicts with the same
keys in the same order, a set union's one allocation, and builtin type calls
(`bool`, `int`, `float`, `str`, `tuple`, `list`, `bytes`) in functions with
no method call of their own, whose sites compiled code now learns."""

import gc
import unittest
import weakref

N = 300


class BytesStripTests(unittest.TestCase):
    def test_strip_family(self):
        for _ in range(N):
            b = b"  hi  "
            self.assertEqual(b.strip(), b"hi")
            self.assertEqual(b.lstrip(), b"hi  ")
            self.assertEqual(b.rstrip(), b"  hi")
            self.assertEqual(b"\t\n\r\x0b\x0c x".strip(), b"x")
            self.assertEqual(b"   ".strip(), b"")
            self.assertEqual(b"   ".lstrip(), b"")
            self.assertEqual(b"   ".rstrip(), b"")
            self.assertEqual(b"".strip(), b"")
            self.assertEqual(b"xxhixx".strip(b"x"), b"hi")
            self.assertEqual(b"xyhiyx".strip(b"xy"), b"hi")
            self.assertEqual(b"abcdehiedcba".strip(b"abcde"), b"hi")
            self.assertEqual(b"xxhixx".lstrip(b"x"), b"hixx")
            self.assertEqual(b"xxhixx".rstrip(b"x"), b"xxhi")
            self.assertEqual(b"hi".strip(b""), b"hi")
            self.assertEqual(b"hi".strip(None), b"hi")
            self.assertEqual(b"xhix".strip(bytearray(b"x")), b"hi")
            self.assertEqual(b"xhix".strip(memoryview(b"x")), b"hi")
            c = b"hi"
            self.assertIs(c.strip(), c)
            self.assertIs(c.lstrip(), c)
            self.assertIs(c.rstrip(b"x"), c)
            with self.assertRaises(TypeError):
                b"hi".strip("h")
            with self.assertRaises(TypeError):
                b"hi".strip(5)

    def test_bytearray_strip_copies(self):
        for _ in range(N):
            a = bytearray(b" hi ")
            r = a.strip()
            self.assertEqual(r, bytearray(b"hi"))
            self.assertIs(type(r), bytearray)
            b = bytearray(b"hi")
            r = b.strip()
            self.assertIsNot(r, b)
            self.assertEqual(r, b)
            self.assertEqual(bytearray(b"xxhi").lstrip(b"x"), bytearray(b"hi"))

    def test_upper_lower(self):
        long = bytes(range(256))
        for _ in range(N):
            self.assertEqual(b"Hello, World 1".upper(), b"HELLO, WORLD 1")
            self.assertEqual(b"Hello, World 1".lower(), b"hello, world 1")
            self.assertEqual(b"".upper(), b"")
            self.assertEqual(b"\xe9a".upper(), b"\xe9A")
            self.assertEqual((b"a" * 64).upper(), b"A" * 64)
            self.assertEqual((b"a" * 65).upper(), b"A" * 65)
            self.assertEqual(long.upper().lower(), long.lower())
            r = bytearray(b"aB").upper()
            self.assertEqual(r, bytearray(b"AB"))
            self.assertIs(type(r), bytearray)
            with self.assertRaises(TypeError):
                b"a".upper(1)

    def test_replace(self):
        for _ in range(N):
            self.assertEqual(b"hello".replace(b"l", b"L"), b"heLLo")
            self.assertEqual(b"hello".replace(b"z", b"L"), b"hello")
            self.assertEqual(b"".replace(b"l", b"L"), b"")
            self.assertEqual((b"ab" * 40).replace(b"a", b"c"), b"cb" * 40)
            self.assertEqual(b"hello".replace(b"l", b"L", 1), b"heLlo")
            self.assertEqual(b"hello".replace(b"ll", b"L"), b"heLo")
            self.assertEqual(b"hello".replace(b"l", b""), b"heo")
            self.assertEqual(b"ab".replace(b"", b"-"), b"-a-b-")
            self.assertEqual(b"hello".replace(bytearray(b"l"), b"L"), b"heLLo")
            r = bytearray(b"hello").replace(b"l", b"L")
            self.assertEqual(r, bytearray(b"heLLo"))
            self.assertIs(type(r), bytearray)
            with self.assertRaises(TypeError):
                b"hello".replace("l", b"L")


class DictClearTests(unittest.TestCase):
    def test_clear(self):
        for _ in range(N):
            d = {"a": 1, "b": 2}
            it = iter(d)
            d.clear()
            self.assertEqual(d, {})
            self.assertEqual(len(d), 0)
            with self.assertRaises(RuntimeError):
                next(it)
            d["c"] = 3
            self.assertEqual(list(d.items()), [("c", 3)])
            d.clear()
            d.clear()
            self.assertEqual(d, {})
            e = {}
            e.clear()
            self.assertEqual(e, {})

    def test_clear_finalizer_reads_dict(self):
        seen = []

        class F:
            def __init__(self, d):
                self.d = d

            def __del__(self):
                seen.append(len(self.d))

        for _ in range(N // 10):
            del seen[:]
            d = {}
            d["x"] = F(d)
            d["y"] = 1
            d.clear()
            self.assertEqual(seen, [0])
            self.assertEqual(d, {})

    def test_clear_large_and_after_removals(self):
        for _ in range(N // 10):
            d = {i: str(i) for i in range(100)}
            for i in range(0, 100, 2):
                del d[i]
            d.clear()
            self.assertEqual(len(d), 0)
            d.update(a=1)
            self.assertEqual(d, {"a": 1})

    def test_instance_dict_clear(self):
        class K:
            pass

        for _ in range(N):
            k = K()
            k.a = 1
            k.b = 2
            k.__dict__.clear()
            self.assertFalse(hasattr(k, "a"))
            k.c = 3
            self.assertEqual(k.c, 3)

    def test_dict_subclass_and_views(self):
        class D(dict):
            pass

        for _ in range(N):
            d = D(a=1)
            keys = d.keys()
            d.clear()
            self.assertEqual(len(keys), 0)
            self.assertEqual(list(d), [])


class ListConcatTests(unittest.TestCase):
    def test_concat(self):
        a = [1, 2]
        b = [3, [4]]
        for _ in range(N):
            c = a + b
            self.assertEqual(c, [1, 2, 3, [4]])
            self.assertIs(c[3], b[1])
            self.assertEqual(a + a, [1, 2, 1, 2])
            self.assertEqual([] + [], [])
            self.assertEqual(a, [1, 2])
            with self.assertRaises(TypeError):
                a + (1,)


class BytesFindTests(unittest.TestCase):
    def test_find(self):
        b = b"hello world"
        for _ in range(N):
            self.assertEqual(b.find(b"w"), 6)
            self.assertEqual(b.find(b"world"), 6)
            self.assertEqual(b.find(b"z"), -1)
            self.assertEqual(b.find(b""), 0)
            self.assertEqual(b"".find(b""), 0)
            self.assertEqual(b"".find(b"a"), -1)
            self.assertEqual(b"ab".find(b"abc"), -1)
            self.assertEqual(b.find(b"o", 5), 7)
            self.assertEqual(b.find(b"o", 5, 7), -1)
            self.assertEqual(b.find(111), 4)
            self.assertEqual(b.find(bytearray(b"lo")), 3)
            self.assertEqual(b.index(b"w"), 6)
            self.assertEqual(bytearray(b).find(b"w"), 6)
            with self.assertRaises(TypeError):
                b.find("w")
            with self.assertRaises(TypeError):
                b.find()


class ListSliceTests(unittest.TestCase):
    def test_slices(self):
        xs = [1, 2, 3, 4, 5, 6]
        for _ in range(N):
            self.assertEqual(xs[::2], [1, 3, 5])
            self.assertEqual(xs[1::2], [2, 4, 6])
            self.assertEqual(xs[::-1], [6, 5, 4, 3, 2, 1])
            self.assertEqual(xs[::-2], [6, 4, 2])
            self.assertEqual(xs[1:-1], [2, 3, 4, 5])
            self.assertEqual(xs[4:1], [])
            self.assertEqual(xs[-100:100], xs)
            self.assertEqual(xs[5:0:-2], [6, 4, 2])
            self.assertEqual(xs[::7], [1])
            self.assertEqual(xs[True:], [2, 3, 4, 5, 6])
            self.assertEqual(xs[2 ** 70:], [])
            self.assertEqual(xs[:-2 ** 70], [])
            self.assertEqual([1, 2, 3][::2], [1, 3])
            ys = xs[:]
            self.assertIsNot(ys, xs)
            self.assertEqual(ys, xs)
            with self.assertRaises(ValueError):
                xs[::0]
            with self.assertRaises(TypeError):
                xs[::1.0]
            with self.assertRaises(TypeError):
                xs["a":]

    def test_index_bounds(self):
        class I:
            def __init__(self, v):
                self.v = v

            def __index__(self):
                return self.v

        xs = [1, 2, 3, 4, 5, 6]
        for _ in range(N):
            self.assertEqual(xs[I(1):I(5):I(2)], [2, 4])

    def test_bound_shrinks_the_list(self):
        class Shrink:
            def __init__(self, xs):
                self.xs = xs

            def __index__(self):
                del self.xs[2:]
                return 0

        for _ in range(N):
            xs = [1, 2, 3, 4]
            self.assertEqual(xs[Shrink(xs):], [1, 2])

    def test_slice_shares_items_and_is_collected(self):
        class Node:
            pass

        for _ in range(N // 10):
            n = Node()
            xs = [n, 1, 2]
            ys = xs[::2]
            self.assertIs(ys[0], n)
            n.ref = ys
            w = weakref.ref(n)
            del n, xs, ys
            gc.collect()
            self.assertIsNone(w())

    def test_slice_in_a_loop(self):
        xs = list(range(10))
        total = 0
        for i in range(N * 10):
            total += len(xs[i % 5::2])
        self.assertEqual(total, sum(len(xs[i % 5::2]) for i in range(5)) * N * 2)


class Eq:
    calls = 0

    def __init__(self, v):
        self.v = v

    def __eq__(self, o):
        Eq.calls += 1
        return isinstance(o, Eq) and self.v == o.v

    def __hash__(self):
        return hash(self.v)


class DictEqTests(unittest.TestCase):
    def test_same_keys_same_order(self):
        a = {"a": 1, "b": 2}
        b = {"a": 1, "b": 2}
        c = {"a": 1, "b": 3}
        for _ in range(N):
            self.assertTrue(a == b)
            self.assertFalse(a != b)
            self.assertFalse(a == c)
            self.assertTrue(a != c)
            self.assertTrue(a == a)
            self.assertTrue({} == {})
            self.assertFalse(a == {"a": 1})

    def test_other_orders_and_keys(self):
        a = {"a": 1, "b": 2}
        for _ in range(N):
            self.assertTrue(a == {"b": 2, "a": 1})
            self.assertFalse(a == {"a": 1, "c": 2})
            self.assertFalse(a == {"c": 1, "b": 2})
            self.assertFalse(a == {"a": 2, "c": 2})
            self.assertTrue({1: "x", 2: "y"} == {1: "x", 2: "y"})
            self.assertTrue({1: "x"} == {True: "x"})
            self.assertTrue({1: "x"} == {1.0: "x"})
            self.assertFalse({1: "x", 2: "y"} == {1: "x", 3: "y"})
            k = "".join(["a", "b"])
            self.assertTrue({k: 1} == {"ab": 1})
            self.assertTrue({(1, 2): 1, "z": 2} == {(1, 2): 1, "z": 2})

    def test_values(self):
        nan = float("nan")
        for _ in range(N):
            self.assertTrue({"a": nan} == {"a": nan})
            self.assertFalse({"a": float("nan")} == {"a": float("nan")})
            self.assertTrue({"a": {"b": [1, 2]}} == {"a": {"b": [1, 2]}})
            self.assertFalse({"a": {"b": [1, 2]}} == {"a": {"b": [1, 3]}})
            self.assertTrue({"a": 1, "b": 2.0} == {"a": 1.0, "b": 2})
            self.assertFalse({"a": 1, "b": "2"} == {"a": 1, "b": 2})

    def test_python_eq_values_and_keys(self):
        for _ in range(N // 10):
            Eq.calls = 0
            self.assertTrue({"a": Eq(1), "b": Eq(2)} == {"a": Eq(1), "b": Eq(2)})
            self.assertEqual(Eq.calls, 2)
            Eq.calls = 0
            # The first unequal value decides: the second isn't compared.
            self.assertFalse({"a": Eq(1), "b": Eq(2)} == {"a": Eq(9), "b": Eq(2)})
            self.assertEqual(Eq.calls, 1)
            self.assertTrue({Eq(1): 1} == {Eq(1): 1})
            Eq.calls = 0
            self.assertFalse({"a": 1, Eq(1): 2} == {"a": 2, Eq(1): 2})
            self.assertEqual(Eq.calls, 0)

    def test_after_removals(self):
        for _ in range(N):
            a = {"x": 0, "a": 1, "b": 2}
            b = {"a": 1, "y": 0, "b": 2}
            del a["x"]
            del b["y"]
            self.assertTrue(a == b)
            b["b"] = 5
            self.assertFalse(a == b)


class SetUnionTests(unittest.TestCase):
    def test_union(self):
        a = {1, 2}
        b = {2, 3}
        for _ in range(N):
            c = a | b
            self.assertEqual(c, {1, 2, 3})
            self.assertEqual(a, {1, 2})
            self.assertEqual(b, {2, 3})
            self.assertEqual(a | set(), a)
            self.assertIsNot(a | set(), a)
            self.assertEqual(set() | b, b)
            self.assertIs(type(frozenset(a) | b), frozenset)
            self.assertEqual(a.union(b, {9}), {1, 2, 3, 9})
            big = a | set(range(100))
            self.assertEqual(len(big), 100)
            big.add(1000)
            self.assertIn(1000, big)


class Truthy:
    def __init__(self, v):
        self.v = v

    def __bool__(self):
        return self.v


class Sized:
    def __init__(self, n):
        self.n = n

    def __len__(self):
        return self.n


class Num:
    def __int__(self):
        return 7

    def __float__(self):
        return 2.5

    def __str__(self):
        return "num"


def bools(vals):
    out = []
    for v in vals:
        out += [bool(v)]
    return out


def ints(vals):
    out = []
    for v in vals:
        out += [int(v)]
    return out


def floats(vals):
    out = []
    for v in vals:
        out += [float(v)]
    return out


def strs(vals):
    out = []
    for v in vals:
        out += [str(v)]
    return out


def tuples(vals):
    out = []
    for v in vals:
        out += [tuple(v)]
    return out


def lists(vals):
    out = []
    for v in vals:
        out += [list(v)]
    return out


def byteses(vals):
    out = []
    for v in vals:
        out += [bytes(v)]
    return out


def bool_of_lists(xs, k):
    c = 0
    for i in range(k):
        if bool(xs):
            c += 1
    return c


def either(vals, i):
    t = tuple if i % 2 else list
    out = []
    for v in vals:
        out += [t(v)]
    return out


class TypeCallTests(unittest.TestCase):
    def test_bool(self):
        vals = [0, 1, -1, 0.0, 0.5, float("nan"), None, "", "a", b"", b"x",
                (), (0,), [], [0], {}, {0: 0}, set(), {0}, frozenset(),
                frozenset([0]), True, False, 2 ** 70, range(0), range(1),
                Truthy(True), Truthy(False), Sized(0), Sized(3), object()]
        want = [False, True, True, False, True, True, False, False, True,
                False, True, False, True, False, True, False, True, False,
                True, False, True, True, False, True, False, True, True,
                False, False, True, True]
        for _ in range(N):
            self.assertEqual(bools(vals), want)

    def test_bool_of_a_list_in_a_loop(self):
        xs = [1]
        for _ in range(N // 10):
            self.assertEqual(bool_of_lists(xs, 100), 100)
        self.assertEqual(bool_of_lists([], 100), 0)

    def test_int(self):
        vals = [5, True, 3.9, -3.9, "12", " 12 ", "-7", "1_000", 2 ** 70,
                1e30, "9" * 30, Num(), b"42"]
        want = [5, 1, 3, -3, 12, 12, -7, 1000, 2 ** 70, 10 ** 30 + (int(1e30) - 10 ** 30),
                int("9" * 30), 7, 42]
        for _ in range(N):
            self.assertEqual(ints(vals), want)
        for bad, exc in (("0x10", ValueError), ("", ValueError), ("a", ValueError),
                         (float("inf"), OverflowError), (float("nan"), ValueError),
                         (None, TypeError), ([], TypeError)):
            for _ in range(N // 10):
                with self.assertRaises(exc):
                    ints([1, bad])

    def test_float(self):
        vals = [1.5, 2, True, "1.5", " 2 ", "1e3", "inf", Num(), 2 ** 60]
        want = [1.5, 2.0, 1.0, 1.5, 2.0, 1000.0, float("inf"), 2.5, float(2 ** 60)]
        for _ in range(N):
            got = floats(vals)
            self.assertEqual(got, want)
            self.assertTrue(all(type(x) is float for x in got))
        for _ in range(N // 10):
            with self.assertRaises(ValueError):
                floats([1, "abc"])
            with self.assertRaises(TypeError):
                floats([1, None])

    def test_str(self):
        s = "text"
        vals = [5, -12, s, None, 1.5, True, b"x", Num(), (1, "a"), 2 ** 70]
        want = ["5", "-12", "text", "None", "1.5", "True", "b'x'", "num",
                "(1, 'a')", str(2 ** 70)]
        for _ in range(N):
            got = strs(vals)
            self.assertEqual(got, want)
            self.assertIs(got[2], s)

    def test_tuple_and_list(self):
        t = (1, 2)
        xs = [3, [4]]
        vals = [t, xs, "ab", range(2), {"k": 1}, (c for c in "xy"), [], ()]
        for _ in range(N):
            vals[5] = (c for c in "xy")
            got = tuples(vals)
            self.assertEqual(got, [(1, 2), (3, [4]), ("a", "b"), (0, 1), ("k",),
                                   ("x", "y"), (), ()])
            self.assertIs(got[0], t)
            self.assertIs(got[1][1], xs[1])
            vals[5] = (c for c in "xy")
            got = lists(vals)
            self.assertEqual(got, [[1, 2], [3, [4]], ["a", "b"], [0, 1], ["k"],
                                   ["x", "y"], [], []])
            self.assertIsNot(got[1], xs)
            self.assertIs(got[1][1], xs[1])
            got[1].append(5)
            self.assertEqual(xs, [3, [4]])
        for _ in range(N // 10):
            with self.assertRaises(TypeError):
                tuples([(1,), 5])
            with self.assertRaises(TypeError):
                lists([[1], None])

    def test_alternating_types_at_one_site(self):
        vals = [(1, 2), [3]]
        for i in range(N):
            got = either(vals, i)
            if i % 2:
                self.assertEqual(got, [(1, 2), (3,)])
            else:
                self.assertEqual(got, [[1, 2], [3]])

    def test_list_copy_is_collected(self):
        class Node:
            pass

        for _ in range(N // 10):
            n = Node()
            ys = lists([[n]])[0]
            n.ref = ys
            w = weakref.ref(n)
            del n, ys
            gc.collect()
            self.assertIsNone(w())

    def test_bytes(self):
        vals = [[1, 2, 3], (65, 66), range(3), [], [True, 0], b"ab",
                bytearray(b"cd"), 2, [255]]
        want = [b"\x01\x02\x03", b"AB", b"\x00\x01\x02", b"", b"\x01\x00",
                b"ab", b"cd", b"\x00\x00", b"\xff"]
        for _ in range(N):
            got = byteses(vals)
            self.assertEqual(got, want)
            self.assertTrue(all(type(x) is bytes for x in got))
            self.assertEqual(bytearray([1, 2, 3]), bytearray(b"\x01\x02\x03"))
        for bad, exc in (([256], ValueError), ([-1], ValueError), ([1.5], TypeError),
                         (["a"], TypeError), ([1, None], TypeError), (-1, ValueError)):
            for _ in range(N // 10):
                with self.assertRaises(exc):
                    byteses([[1], bad])


if __name__ == "__main__":
    unittest.main()
