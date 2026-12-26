"""`%x` and `%X` of ints, small and big, with no flags, a zero flag, a
width or both (the shapes that render straight into the output), agree
with `format()` and with fixed expected text, as the other flag shapes
and other operand types keep their own behavior (errors included); and
`list.pop()` with and without an index returns and removes the right
item at every position."""
import unittest

VALUES = [0, 1, 9, 10, 15, 16, 255, 256, 4095, 2**31 - 1, 2**32, 2**63 - 1,
          2**63, 2**64 - 1, 2**64, 2**100 + 12345, 2**128 - 1, 3**90]
VALUES = VALUES + [-v for v in VALUES if v]


class Idx:
    def __init__(self, n):
        self.n = n

    def __index__(self):
        return self.n


class PercentHexTest(unittest.TestCase):
    def test_against_format(self):
        for rounds in range(3):
            for v in VALUES:
                for kind in "xX":
                    self.assertEqual(("%" + kind) % v, format(v, kind))
                    for w in (0, 1, 2, 8, 17, 32, 40):
                        self.assertEqual(("%%%d%s" % (w, kind)) % v,
                                         format(v, "%d%s" % (w, kind)))
                        self.assertEqual(("%%0%d%s" % (w, kind)) % v,
                                         format(v, "0%d%s" % (w, kind)))

    def test_fixed_text(self):
        self.assertEqual("%x" % 255, "ff")
        self.assertEqual("%X" % 255, "FF")
        self.assertEqual("%05x" % -255, "-00ff")
        self.assertEqual("%5x" % -255, "  -ff")
        self.assertEqual("%02x" % 0, "00")
        self.assertEqual("%x" % 0, "0")
        self.assertEqual("%032x" % (2**128 - 1), "f" * 32)
        self.assertEqual("%032x" % 2**64, "00000000000000010000000000000000")
        self.assertEqual("%x" % -2**64, "-10000000000000000")
        self.assertEqual("%040X" % 3**90, format(3**90, "040X"))
        self.assertEqual(len("%040X" % 3**90), 40)
        self.assertEqual("[%x|%02X|%4x]" % (10, 11, 12), "[a|0B|   c]")
        self.assertEqual(b"%02x" % 10, b"0a")
        self.assertEqual(b"%x" % 2**70, b"400000000000000000")

    def test_other_shapes_unchanged(self):
        self.assertEqual("%#x" % 255, "0xff")
        self.assertEqual("%#06x" % 255, "0x00ff")
        self.assertEqual("%-6x|" % 255, "ff    |")
        self.assertEqual("%+x" % 255, "+ff")
        self.assertEqual("% x" % 255, " ff")
        self.assertEqual("%.4x" % 255, "00ff")
        self.assertEqual("%*x" % (6, 255), "    ff")
        self.assertEqual("%x" % True, "1")
        self.assertEqual("%04x" % Idx(31), "001f")
        with self.assertRaises(TypeError):
            "%x" % 3.0
        with self.assertRaises(TypeError):
            "%02x" % "ff"


class FormatBigTest(unittest.TestCase):
    def test_format_big_ints(self):
        n = 2**70
        for rounds in range(400):
            self.assertEqual(format(n), "1180591620717411303424")
            self.assertEqual(format(n, ""), "1180591620717411303424")
            self.assertEqual(format(-n, "x"), "-400000000000000000")
            self.assertEqual(format(n, ","), "1,180,591,620,717,411,303,424")
            self.assertEqual(format(n, "_x"), "40_0000_0000_0000_0000")
            self.assertEqual(format(n, "#x"), "0x400000000000000000")
            self.assertEqual(format(n, "032X"),
                             "00000000000000400000000000000000")
            self.assertEqual(format(n, "e"), "1.180592e+21")
            self.assertEqual(f"{n:>24}", "  1180591620717411303424")
            self.assertEqual(f"{3**90:x}", format(3**90, "x"))
        with self.assertRaises(ValueError):
            format(n, "s")


class ListPopTest(unittest.TestCase):
    def test_pop_every_position(self):
        for n in range(6):
            for rounds in range(40):
                xs = [str(i) for i in range(n)]
                out = []
                while xs:
                    out.append(xs.pop())
                self.assertEqual(out, [str(i) for i in reversed(range(n))])
                for i in range(-n, n):
                    ys = list(range(n))
                    want = ys[i]
                    self.assertEqual(ys.pop(i), want)
                    zs = list(range(n))
                    del zs[i]
                    self.assertEqual(ys, zs)

    def test_pop_errors(self):
        with self.assertRaises(IndexError):
            [].pop()
        with self.assertRaises(IndexError):
            [1].pop(1)
        with self.assertRaises(IndexError):
            [1].pop(-2)
        xs = [1, 2]
        self.assertEqual(xs.pop(-1), 2)
        self.assertEqual(xs.pop(0), 1)
        self.assertEqual(xs, [])

    def test_pop_in_a_hot_function(self):
        def churn(xs, k):
            xs.append(k)
            xs.append(k + 1)
            a = xs.pop()
            b = xs.pop()
            return a - b
        xs = []
        for i in range(3000):
            self.assertEqual(churn(xs, i), 1)
        self.assertEqual(xs, [])


if __name__ == "__main__":
    unittest.main()
