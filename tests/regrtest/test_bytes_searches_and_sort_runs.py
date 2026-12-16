"""bytes.replace() and bytes.split() over long data, keyed sorts over
presorted runs and ties, short ASCII case maps, and str.split() of long
lines with a limit."""

import random
import unittest


class BytesSearchTests(unittest.TestCase):
    def test_replace_long_dense(self):
        data = b"abcab" * 200
        self.assertEqual(data.replace(b"ab", b"xyz"), b"xyzcxyz" * 200)
        self.assertEqual(data.replace(b"ab", b""), b"c" * 200)
        self.assertEqual(data.replace(b"ab", b"Q", 3), b"QcQQ" + data[7:])

    def test_replace_counts(self):
        data = b"aaaa" * 100
        for count in (-5, -1, 0, 1, 2, 7, 199, 200, 201, 1000):
            with self.subTest(count=count):
                got = data.replace(b"aa", b"b", count)
                if count < 0 or count >= 200:
                    want = b"b" * 200
                else:
                    want = b"b" * count + b"a" * (400 - 2 * count)
                self.assertEqual(got, want)

    def test_replace_overlapping_needle(self):
        self.assertEqual((b"aaa" * 100).replace(b"aa", b"-"), b"-" * 150)
        self.assertEqual(b"aaaaa".replace(b"aa", b"b"), b"bba")
        long = b"a" * 301
        self.assertEqual(long.replace(b"aa", b"b"), b"b" * 150 + b"a")

    def test_replace_bytearray_and_long_needle(self):
        data = bytearray(b"0123456789abcdefghij" * 30)
        got = data.replace(b"0123456789abcdefghij", b"!")
        self.assertIsInstance(got, bytearray)
        self.assertEqual(got, bytearray(b"!" * 30))

    def test_split_long(self):
        data = b"ab--cd--" * 100
        self.assertEqual(data.split(b"--"), [b"ab", b"cd"] * 100 + [b""])
        self.assertEqual(data.split(b"--", 3), [b"ab", b"cd", b"ab", data[12:]])
        self.assertEqual(data.split(b"--", 0), [data])
        self.assertEqual(bytearray(data).split(b"--", 1), [bytearray(b"ab"), bytearray(data[4:])])
        self.assertEqual((b"aaa" * 200).split(b"aa"), (b"aaa" * 200).split(b"aa", -1))
        with self.assertRaises(ValueError):
            data.split(b"")


class KeyedSortTests(unittest.TestCase):
    def test_runs_sorted_like_plain_sort(self):
        words = ["Word%d" % i for i in range(300)]
        self.assertEqual(sorted(words, key=str.lower), sorted(words))
        self.assertEqual(sorted(words, key=str.lower, reverse=True), sorted(words, reverse=True))
        self.assertEqual(sorted(words, key=str.casefold), sorted(words))

    def test_ties_stay_in_order(self):
        r = random.Random(7)
        items = ["%s%d" % (r.choice(["ab", "AB", "Ab", "cd", "CD"]), i) for i in range(200)]
        keyed = [(s[:2], s) for s in items]
        got = sorted(items, key=lambda s: s[:2].lower())
        want = [s for _, s in sorted(keyed, key=lambda p: p[0].lower())]
        self.assertEqual(got, want)
        got = sorted(items, key=lambda s: s[:2].lower(), reverse=True)
        expect = sorted(items, key=lambda s: s[:2].lower())
        expect_groups = {}
        for s in expect:
            expect_groups.setdefault(s[:2].lower(), []).append(s)
        want = [s for k in sorted(expect_groups, reverse=True) for s in expect_groups[k]]
        self.assertEqual(got, want)

    def test_int_keys_ties_and_reverse(self):
        r = random.Random(11)
        pairs = [(r.randrange(20), i) for i in range(300)]
        got = sorted(pairs, key=lambda p: p[0])
        self.assertEqual(got, sorted(pairs))
        got = sorted(pairs, key=lambda p: p[0], reverse=True)
        self.assertEqual(got, sorted(pairs, key=lambda p: (-p[0], p[1])))
        xs = list(range(100)) + list(range(50))
        self.assertEqual(sorted(xs, key=abs), sorted(xs))
        lst = [(3, "c"), (1, "a"), (3, "a"), (1, "b")]
        lst.sort(key=lambda p: p[0], reverse=True)
        self.assertEqual(lst, [(3, "c"), (3, "a"), (1, "a"), (1, "b")])


class ShortAsciiCaseTests(unittest.TestCase):
    def test_against_char_maps(self):
        r = random.Random(3)
        alpha = "".join(chr(i) for i in range(32, 127)) + "\x00\x01\x7f"
        for n in range(0, 20):
            for _ in range(40):
                s = "".join(r.choice(alpha) for _ in range(n))
                self.assertEqual(s.lower(), "".join(c.lower() for c in s))
                self.assertEqual(s.upper(), "".join(c.upper() for c in s))

    def test_edges(self):
        self.assertEqual("@[`{".lower(), "@[`{")
        self.assertEqual("@[`{".upper(), "@[`{")
        self.assertEqual("AZaz".lower(), "azaz")
        self.assertEqual("AZaz".upper(), "AZAZ")
        self.assertEqual(("Ab" * 8).lower(), "ab" * 8)
        self.assertEqual(("Ab" * 8).upper(), "AB" * 8)
        self.assertEqual(("Ab" * 9).lower(), "ab" * 9)
        s = "already"
        self.assertEqual(s.lower(), s)
        self.assertEqual(len("Word12".lower()), 6)
        self.assertEqual("Word12".lower().upper(), "WORD12")

    def test_subclass_result_is_str(self):
        class S(str):
            pass

        got = S("HeLLo").lower()
        self.assertIs(type(got), str)
        self.assertEqual(got, "hello")


class LongSplitTests(unittest.TestCase):
    def test_dense_and_sparse(self):
        dense = "a,b," * 200
        self.assertEqual(dense.split(",", 10), ["a", "b"] * 5 + [dense[20:]])
        self.assertEqual(dense.split(","), ["a", "b"] * 200 + [""])
        sparse = ("x" * 199 + ",") * 5
        self.assertEqual(sparse.split(","), ["x" * 199] * 5 + [""])
        mixed = "ab,cd,ef," * 8 + "x" * 300 + ",y,z" * 20
        self.assertEqual(mixed.split(","), mixed.split(",", -1))
        self.assertEqual(len(mixed.split(",")), 24 + 1 + 40)
        for k in (0, 1, 23, 24, 25, 30, 64, 65, 100):
            with self.subTest(k=k):
                parts = mixed.split(",", k)
                self.assertEqual(",".join(parts), mixed)
                self.assertEqual(len(parts), min(k, 64) + 1)

    def test_boundaries(self):
        for text in ("a" * 64 + ",", "a" * 63 + ",b", "," * 130, ",,," * 40, "\u00e9," * 50):
            for k in (-1, 0, 1, 2, 63, 64, 65, 200):
                with self.subTest(text=text[:5], k=k):
                    parts = text.split(",", k)
                    self.assertEqual(",".join(parts), text)
                    if k < 0:
                        self.assertNotIn(",", "".join(parts))


if __name__ == "__main__":
    unittest.main()
