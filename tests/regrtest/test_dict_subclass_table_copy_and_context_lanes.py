"""A dict subclass built from a dict copies the dict's table whole;
`decimal.getcontext`, `dict.fromkeys`, `hmac.compare_digest`,
`zlib.decompressobj` and `json`'s scanner constructor run in place from
compiled code; and a decimal context's flag mapping copies without a
call a key. Each behaves as the general path does."""

import decimal
import hmac
import json
import unittest
import zlib
from collections import OrderedDict

N = 300


class Plain(dict):
    pass


class Noisy(dict):
    """A subclass whose own `__setitem__` the constructor never calls."""

    stored = 0

    def __setitem__(self, key, value):
        Noisy.stored += 1
        dict.__setitem__(self, key, value)


class Odd:
    def __init__(self, v):
        self.v = v

    def __hash__(self):
        return 1

    def __eq__(self, other):
        return isinstance(other, Odd) and self.v == other.v


class DictSubclassInit(unittest.TestCase):
    def test_copy_of_a_dict(self):
        src = {"a": 1, 2: [3], (4, 5): None, 6.5: "x"}
        for _ in range(N):
            d = Plain(src)
        self.assertEqual(d, src)
        self.assertIs(type(d), Plain)
        self.assertEqual(list(d), list(src))
        self.assertIs(d[2], src[2])
        d["new"] = 1
        del d["a"]
        self.assertEqual(src, {"a": 1, 2: [3], (4, 5): None, 6.5: "x"})
        src["later"] = 2
        self.assertNotIn("later", d)

    def test_keywords_and_empty(self):
        for _ in range(N):
            got = (Plain({"a": 1}, b=2), Plain(a=1), Plain(), Plain({}), Plain({}, a=3), Plain({"a": 1}, a=9))
        self.assertEqual(got, ({"a": 1, "b": 2}, {"a": 1}, {}, {}, {"a": 3}, {"a": 9}))
        self.assertEqual(list(got[0]), ["a", "b"])

    def test_init_again_merges(self):
        d = Plain({"a": 1, "b": 2})
        for i in range(N):
            d.__init__({"b": i, "c": 3})
        self.assertEqual(d, {"a": 1, "b": N - 1, "c": 3})
        self.assertEqual(list(d), ["a", "b", "c"])
        d.__init__(d)
        self.assertEqual(d, {"a": 1, "b": N - 1, "c": 3})
        e = Plain()
        e.__init__(e)
        self.assertEqual(e, {})

    def test_setitem_override_is_not_called(self):
        Noisy.stored = 0
        for _ in range(N):
            d = Noisy({"a": 1, "b": 2})
        self.assertEqual((Noisy.stored, dict(d)), (0, {"a": 1, "b": 2}))
        d["c"] = 3
        self.assertEqual(Noisy.stored, 1)

    def test_colliding_keys(self):
        src = {Odd(i): i for i in range(6)}
        for _ in range(20):
            d = Plain(src)
        self.assertEqual(len(d), 6)
        self.assertEqual(d[Odd(4)], 4)
        self.assertNotIn(Odd(9), d)

    def test_other_sources(self):
        od = OrderedDict([("x", 1), ("y", 2)])
        for _ in range(N):
            got = (Plain(od), Plain([("a", 1), ("b", 2)]), Plain(Plain({"k": 1})),
                   Plain(zip("ab", (1, 2))), Plain({"a": 1}.items()))
        self.assertEqual(got, ({"x": 1, "y": 2}, {"a": 1, "b": 2}, {"k": 1}, {"a": 1, "b": 2}, {"a": 1}))
        for bad in (5, [1], [(1, 2, 3)]):
            with self.assertRaises((TypeError, ValueError)):
                Plain(bad)
        with self.assertRaises(TypeError):
            Plain({}, {})

    def test_unhashable_and_values_alive(self):
        import weakref

        class Node:
            pass

        n = Node()
        r = weakref.ref(n)
        d = Plain({"n": n})
        del n
        self.assertIsNotNone(r())
        del d
        import gc

        gc.collect()
        self.assertIsNone(r())


class InPlaceNatives(unittest.TestCase):
    def test_getcontext(self):
        first = decimal.getcontext()
        for _ in range(N):
            ctx = decimal.getcontext()
        self.assertIs(ctx, first)
        with decimal.localcontext() as inner:
            for _ in range(N):
                got = decimal.getcontext()
            self.assertIs(got, inner)
            self.assertIsNot(inner, first)
        self.assertIs(decimal.getcontext(), first)
        with self.assertRaises(TypeError):
            decimal.getcontext(1)

    def test_fromkeys(self):
        class Sub(dict):
            pass

        calls = []

        def gen():
            calls.append(1)
            yield "a"
            yield "b"

        for _ in range(N):
            got = (dict.fromkeys("ab"), dict.fromkeys(["x", "y"], 0), Sub.fromkeys(("k",), []), dict.fromkeys(gen(), 1),
                   OrderedDict.fromkeys("ba", 2), dict.fromkeys({"q": 1}), dict.fromkeys(range(3), "v"))
        self.assertEqual(got, ({"a": None, "b": None}, {"x": 0, "y": 0}, {"k": []}, {"a": 1, "b": 1},
                               OrderedDict([("b", 2), ("a", 2)]), {"q": None}, {0: "v", 1: "v", 2: "v"}))
        self.assertIs(type(got[2]), Sub)
        self.assertIs(type(got[4]), OrderedDict)
        self.assertEqual(len(calls), N)
        shared = dict.fromkeys("ab", [])
        self.assertIs(shared["a"], shared["b"])
        for _ in range(5):
            with self.assertRaises(TypeError):
                dict.fromkeys(5)
            with self.assertRaises(TypeError):
                dict.fromkeys([[]])
            with self.assertRaises(TypeError):
                dict.fromkeys()

    def test_compare_digest(self):
        for _ in range(N):
            got = (hmac.compare_digest(b"abc", b"abc"), hmac.compare_digest(b"abc", b"abd"),
                   hmac.compare_digest("abc", "abc"), hmac.compare_digest(b"a", b"ab"))
        self.assertEqual(got, (True, False, True, False))
        for _ in range(5):
            with self.assertRaises(TypeError):
                hmac.compare_digest(b"a", "a")
            with self.assertRaises(TypeError):
                hmac.compare_digest("é", "é")

    def test_json_hooks(self):
        seen = []

        def hook(d):
            seen.append(sorted(d))
            return tuple(sorted(d.items()))

        for _ in range(N):
            got = json.loads('{"a": [1, {"b": null}], "c": 2.5}', object_hook=hook)
            pairs = json.loads('{"x": 1, "y": 2}', object_pairs_hook=list)
            floats = json.loads("[1.5, 2]", parse_float=str, parse_int=float)
        self.assertEqual(got, (("a", [1, (("b", None),)]), ("c", 2.5)))
        self.assertEqual(pairs, [("x", 1), ("y", 2)])
        self.assertEqual(floats, ["1.5", 2.0])
        self.assertEqual(seen[-2:], [["b"], ["a", "c"]])
        for _ in range(5):
            with self.assertRaises(json.JSONDecodeError):
                json.loads("{", object_hook=hook)

    def test_decompressobj(self):
        blob = zlib.compress(b"hello world " * 50)
        for _ in range(60):
            d = zlib.decompressobj()
            out = d.decompress(blob[:20]) + d.decompress(blob[20:]) + d.flush()
        self.assertEqual(out, b"hello world " * 50)
        self.assertTrue(d.eof)
        for _ in range(5):
            with self.assertRaises(zlib.error):
                zlib.decompressobj().decompress(b"not zlib data")


class ContextMappings(unittest.TestCase):
    def test_flag_mapping_copy(self):
        ctx = decimal.Context()
        ctx.flags[decimal.Inexact] = True
        for _ in range(N):
            flags = ctx.flags.copy()
            traps = ctx.traps.copy()
        self.assertIs(type(flags), dict)
        self.assertEqual(flags, dict(ctx.flags))
        self.assertTrue(flags[decimal.Inexact])
        self.assertEqual(set(traps), set(ctx.traps))
        flags[decimal.Inexact] = False
        self.assertTrue(ctx.flags[decimal.Inexact])

    def test_context_copies_are_independent(self):
        base = decimal.Context(prec=7, traps=[decimal.DivisionByZero])
        for i in range(60):
            c = base.copy()
            c.prec = 3 + i % 5
            c.flags[decimal.Rounded] = True
            c.traps[decimal.Overflow] = True
            d = decimal.Context(prec=9, flags=[decimal.Clamped])
        self.assertEqual((base.prec, base.flags[decimal.Rounded], base.traps[decimal.Overflow]), (7, False, False))
        self.assertTrue(base.traps[decimal.DivisionByZero])
        self.assertEqual((c.prec, c.traps[decimal.DivisionByZero], c.traps[decimal.Overflow]), (3 + 59 % 5, True, True))
        self.assertEqual((d.prec, d.flags[decimal.Clamped], d.flags[decimal.Inexact]), (9, True, False))

    def test_local_contexts(self):
        outer = decimal.getcontext().prec
        for i in range(60):
            with decimal.localcontext() as ctx:
                ctx.prec = 5
                got = decimal.Decimal(1) / decimal.Decimal(3)
            with decimal.localcontext(prec=3, rounding=decimal.ROUND_UP):
                up = decimal.Decimal("1.2341") + 0
        self.assertEqual((str(got), str(up), decimal.getcontext().prec), ("0.33333", "1.24", outer))


if __name__ == "__main__":
    unittest.main()
