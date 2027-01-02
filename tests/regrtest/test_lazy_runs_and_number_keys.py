"""Lazy repeats that skip to where they can end, dictionaries keyed by
floats and by tuples of them, and tables of many consecutive ints."""

import random
import re
import unittest


class LazyRepeats(unittest.TestCase):
    def test_ends_at_a_literal(self):
        s = "a <b>one</b> <b>two\nthree</b> <b>"
        self.assertEqual(re.findall(r"<b>(.*?)</b>", s), ["one"])
        self.assertEqual(re.findall(r"(?s)<b>(.*?)</b>", s),
                         ["one", "two\nthree"])
        self.assertEqual(re.findall(r"<(.+?)>", "<> <a> <bc>"), ["> <a", "bc"])

    def test_item_stops_the_run(self):
        self.assertEqual(re.findall(r"x[a-c]*?z", "xabz xadz xz xccccz"),
                         ["xabz", "xz", "xccccz"])
        self.assertIsNone(re.match(r"\d*?z", "12a3z"))
        self.assertEqual(re.match(r"\d*?z", "123z").end(), 4)

    def test_counts(self):
        s = "x" + "a" * 9 + "b"
        for lo in range(12):
            for hi in range(lo, 13):
                m = re.match("xa{%d,%d}?b" % (lo, hi), s)
                self.assertEqual(m is not None, lo <= 9 <= hi, (lo, hi))
        self.assertEqual(re.match(r"a{2,}?", "aaaa").group(), "aa")
        self.assertEqual(re.match(r"a{2,}?$", "aaaa").group(), "aaaa")

    def test_tails_of_other_kinds(self):
        self.assertEqual(re.match(r".*?(?:cat|dog)", "a big dog").end(), 9)
        self.assertEqual(re.match(r".*?\bdog", "bulldog dog").end(), 11)
        self.assertEqual(re.match(r"(.).*?\1", "abcab").group(), "abca")
        self.assertEqual(re.match(r".*?(?=c)", "abc").group(), "ab")
        self.assertIsNone(re.match(r".*?$", "abc\nd"))
        self.assertEqual(re.match(r"(?s).*?$", "abc\nd").group(), "abc\nd")
        self.assertEqual(re.match(r"(?m).*?$", "abc\nd").group(), "abc")
        self.assertEqual(re.match(r".*?", "abc").group(), "")
        self.assertEqual(re.match(r"(?i).*?B", "xyb").group(), "xyb")
        self.assertEqual(re.match(r"(?i).*?\u017f", "xys").group(), "xys")

    def test_wide_text_and_bytes(self):
        s = "<\u00e9\u4e00\U0001f600> <\u4e00>"
        self.assertEqual(re.findall("<(.*?)>", s),
                         ["\u00e9\u4e00\U0001f600", "\u4e00"])
        self.assertEqual(re.findall("[^\u4e00]*?\u4e00", s),
                         ["<\u00e9\u4e00", "\U0001f600> <\u4e00"])
        self.assertEqual(re.findall(rb"\xff(.*?)\x00", b"\xffab\x00\xff\x00"),
                         [b"ab", b""])

    def test_nested(self):
        s = "k1 = v1;k2=v2 ; bad; k3 =;"
        self.assertEqual(re.findall(r"\s*(\w+?)\s*=\s*(.*?)\s*;", s),
                         [("k1", "v1"), ("k2", "v2"), ("k3", "")])
        self.assertEqual(re.sub(r"/\*.*?\*/", "", "a/* x **/b/**/c/*"),
                         "abc/*")
        self.assertEqual(re.match(r"(?:a.*?b)+c", "a1ba2bc").end(), 7)

    def test_end_position(self):
        p = re.compile(r"a.*?c")
        self.assertIsNone(p.match("abbc", 0, 3))
        self.assertEqual(p.match("abbc", 0, 4).end(), 4)


class NumberKeys(unittest.TestCase):
    def test_hash_agrees_with_ints(self):
        r = random.Random(3)
        for _ in range(3000):
            n = r.getrandbits(r.randrange(1, 200)) >> r.randrange(60)
            f = float(n)
            if n.bit_length() > 1020:
                continue
            for v in (f, -f):
                self.assertEqual(hash(v), hash(int(v)))
        self.assertEqual(hash(0.5), 1152921504606846976)
        self.assertEqual(hash(-0.5), -1152921504606846976)
        self.assertEqual(hash(5e-324), hash(2.0 ** -1074))
        self.assertEqual(hash(float("inf")), 314159)
        self.assertEqual(hash(float("-inf")), -314159)
        self.assertEqual(hash(-1.0), -2)
        self.assertEqual(hash(-0.0), 0)

    def read(self, d, keys):
        got = []
        for k in keys:
            try:
                got.append(d[k])
            except KeyError as e:
                got.append(("missing", e.args[0]))
        return got

    def test_floats_ints_and_bools(self):
        nan = float("nan")
        d = {1: "one", 0.5: "half", True + 1.0: "two", nan: "nan", -0.0: "z"}
        for _ in range(300):
            self.assertEqual(
                self.read(d, [1.0, 1, True, 0.5, 2, 2.0, nan, 0, 0.0, False]),
                ["one", "one", "one", "half", "two", "two", "nan", "z", "z",
                 "z"])
            self.assertEqual(self.read(d, [0.25, 3.0]),
                             [("missing", 0.25), ("missing", 3.0)])
            self.assertNotIn(float("nan"), d)
            self.assertIn(nan, d)
            self.assertIn(0.5, d)
            self.assertIsNone(d.get(1.5))
            self.assertEqual(d.get(2.0), "two")

    def test_stores(self):
        for _ in range(200):
            d = {}
            for x in (1, 1.0, 0.5, 0.5, True, -0.0, 0, 2.5):
                d[x] = d.get(x, 0) + 1
            self.assertEqual(d, {1: 3, 0.5: 2, 0: 2, 2.5: 1})
            self.assertEqual([type(k) for k in d], [int, float, float, float])
            del d[0.5]
            self.assertEqual(d.pop(1.0), 3)
            self.assertEqual(len({0.5, 1, 1.0, 0.5, True}), 2)

    def test_tuples(self):
        nan = float("nan")
        for _ in range(200):
            d = {(0.5, 1): "a", (True, None): "b", (nan,): "n"}
            self.assertEqual(
                self.read(d, [(0.5, 1), (0.5, 1.0), (0.5, True), (1, None),
                              (1.0, None), (nan,)]),
                ["a", "a", "a", "b", "b", "n"])
            self.assertNotIn((0.5, 2), d)
            self.assertNotIn((float("nan"),), d)
            d[0.5, 1.0] = "c"
            self.assertEqual(len(d), 3)
            self.assertEqual(d[0.5, 1], "c")

    def test_a_class_that_equals_floats(self):
        class Half:
            def __hash__(self):
                return hash(0.5)

            def __eq__(self, other):
                return other == 0.5

        d = {Half(): "h"}
        for _ in range(100):
            self.assertEqual(d[0.5], "h")
            self.assertIn(0.5, d)
            self.assertIn((0.5,), {(Half(),): 1})
        d[0.5] = "g"
        self.assertEqual(len(d), 1)


class LargeTables(unittest.TestCase):
    N = 700000

    def check(self, keys):
        n = len(keys)
        d = {}
        for i, k in enumerate(keys):
            d[k] = i
        self.assertEqual(len(d), n)
        t = 0
        for k in keys:
            t += d[k]
        self.assertEqual(t, n * (n - 1) // 2)
        self.assertNotIn(-7, d)
        self.assertNotIn(keys[-1] + 1000001, d)
        for k in keys[::2]:
            del d[k]
        self.assertEqual(len(d), n // 2)
        self.assertEqual(sum(1 for k in keys if k in d), n // 2)
        for k in keys[::4]:
            d[k] = -1
        self.assertEqual(len(d), n // 2 + (n + 3) // 4)
        self.assertEqual(d[keys[0]], -1)
        self.assertEqual(d[keys[1]], 1)

    def test_counted_up(self):
        self.check(range(self.N))

    def test_steps(self):
        self.check(range(5, self.N * 7, 7))
        self.check(range(0, self.N * 8, 8))

    def test_sets(self):
        a = set(range(self.N))
        b = set(range(0, self.N * 2, 2))
        self.assertEqual(len(a & b), self.N // 2)
        self.assertEqual(len(a | b), self.N + self.N // 2)
        self.assertEqual(len(a - b), self.N // 2)
        a.discard(3)
        self.assertNotIn(3, a)
        self.assertIn(4, a)


if __name__ == "__main__":
    unittest.main()
