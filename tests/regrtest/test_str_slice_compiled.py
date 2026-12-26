"""String slices in compiled code (`x[:8]`, `x[i:j]`, `x[-3:]`), on locals,
constants, and temporaries, run past the compile thresholds.

ASCII and non-ASCII text, negative and out-of-range bounds, empty
results, a step, non-integer bounds, and `str` subclasses must all give
what the general subscript gives.
"""

import unittest


class S(str):
    def __getitem__(self, k):
        return "sub"


class Idx:
    def __index__(self):
        return 2


def cuts(x):
    return (x[:8], x[8:12], x[-3:], x[2:-2], x[:0], x[5:2], x[100:], x[-100:3], x[:])


class StrSliceCompiled(unittest.TestCase):
    def test_ascii_and_wide(self):
        for t in ["12345678-1234-5678", "héllo wörld, ça va", "日本語のテキストです", "", "ab"]:
            bounds = [(None, 8), (8, 12), (-3, None), (2, -2), (None, 0), (5, 2), (100, None), (-100, 3), (None, None)]
            want = tuple(str.__getitem__(t, slice(a, b)) for a, b in bounds)
            for _ in range(3000):
                self.assertEqual(cuts(t), want)

    def test_temporaries(self):
        for i in range(3000):
            s = "abc%05d" % i
            self.assertEqual(s.upper()[:3], "ABC")
            self.assertEqual(("x" + s)[-2:], s[-2:])
            self.assertEqual(f"{i:08x}"[4:], ("%08x" % i)[4:])

    def test_other_slices(self):
        t = "abcdefgh"
        for i in range(3000):
            self.assertEqual(t[::2], "aceg")
            self.assertEqual(t[1:7:3], "be")
            self.assertEqual(t[Idx():], "cdefgh")
            self.assertEqual(t[None:2], "ab")
            self.assertEqual(S("abc")[:2], "sub")
            with self.assertRaises(TypeError):
                t["a":]


if __name__ == "__main__":
    unittest.main()
