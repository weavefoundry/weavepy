"""Hexadecimal presentation of ints: the plain forms (x, #x, X, #X)
write their digits once; every other spec takes the full formatter."""

import unittest


VALUES = [0, 1, 9, 10, 15, 16, 255, -1, -255, 2**31, 2**62, 2**63 - 1,
          -2**63, 2**64, -2**70, True, False]
SPECS = ["x", "#x", "X", "#X", "-x", "-#X", " x", "+#x", "08x", "#010X",
         "_x", "#_X", "<8x", ">#8x", "^9X", "*^#9x"]


def expected(v, spec):
    # Built from %-formatting and padding, without format() itself.
    upper = spec.endswith("X")
    alt = "#" in spec
    body = ("%X" if upper else "%x") % abs(int(v))
    if "_" in spec:
        groups = []
        while body:
            groups.append(body[-4:])
            body = body[:-4]
        body = "_".join(reversed(groups))
    if alt:
        body = ("0X" if upper else "0x") + body
    sign = "-" if v < 0 else ("+" if "+" in spec else
                              (" " if " " in spec else ""))
    return sign, body


class IntHexFormatTest(unittest.TestCase):
    def test_plain_forms(self):
        for v in VALUES:
            for spec in ("x", "#x", "X", "#X", "-x", "-#X"):
                sign, body = expected(v, spec)
                want = sign + body
                for _ in range(200):
                    self.assertEqual(format(v, spec), want, (v, spec))
                    self.assertEqual(f"{v:{spec}}", want, (v, spec))

    def test_other_specs_unchanged(self):
        for v in VALUES:
            for spec in SPECS:
                got = format(v, spec)
                self.assertEqual(got, "{:{}}".format(v, spec))
                digits = got.strip(" *").replace("_", "")
                self.assertEqual(int(digits, 16), int(v), (v, spec))

    def test_literal_forms(self):
        for _ in range(200):
            self.assertEqual(f"{255:#x}", "0xff")
            self.assertEqual(f"{-255:#X}", "-0XFF")
            self.assertEqual(f"{4096:x}", "1000")
            self.assertEqual("{:#x}".format(2**63 - 1), "0x7fffffffffffffff")
            self.assertEqual(format(-2**63, "x"), "-8000000000000000")


if __name__ == "__main__":
    unittest.main()
