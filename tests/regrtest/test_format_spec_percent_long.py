"""Format specs in hot loops: the `%` type, non-ASCII fill characters,
and specs longer than a short spec's stack buffer.

Each must render as CPython renders it (the `%` sign counts toward the
width, zero padding included), and an invalid long spec must raise the
same error.
"""

import unittest

CASES = [
    (0.256, ".2%", "25.60%"),
    (0.5, "%", "50.000000%"),
    (-0.125, "+.1%", "-12.5%"),
    (0.1, "010.3%", "00010.000%"),
    (1234.5, "é^20,.2f", "é" * 6 + "1,234.50" + "é" * 6),
    (7, "→>8", "→" * 7 + "7"),
    (3.14159, "0>30.10f", "0000000000000000003.1415900000"),
    (255, "#x", "0xff"),
    (12345678, "_", "12_345_678"),
    (1.5, "*>0000000000000000000000020.3f", "*" * 15 + "1.500"),
    (2.5, "é<00000000000000000000012.1%", "250.0%" + "é" * 6),
]


class FormatSpecPercentLong(unittest.TestCase):
    def test_cases(self):
        for _ in range(1000):
            for value, spec, want in CASES:
                self.assertEqual(format(value, spec), want)
                self.assertEqual(("{:" + spec + "}").format(value), want)

    def test_percent_loop(self):
        for i in range(3000):
            self.assertEqual("{:.1%}".format(i / 1000), "%.1f%%" % (i / 10))

    def test_invalid_long_spec(self):
        with self.assertRaises(ValueError):
            format(1.5, " " * 25 + ">5")


if __name__ == "__main__":
    unittest.main()
