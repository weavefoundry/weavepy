"""str.format_map() and str.format(**mapping) render plain fields in one
pass, and %-formatting writes ints directly; values, specs, conversions and
errors must match the general engine's."""

import unittest


class StrSub(str):
    pass


class EqKey(str):
    def __eq__(self, other):
        return str.__eq__(self, other)

    __hash__ = str.__hash__


class FormatMapOnePassTests(unittest.TestCase):
    def both(self, template, mapping):
        out = template.format_map(mapping)
        self.assertEqual(template.format(**{str(k): v for k, v in mapping.items()}), out)
        return out

    def test_plain_fields(self):
        self.assertEqual(self.both("{a}-{b}", {"a": 1, "b": "x"}), "1-x")
        self.assertEqual(self.both("{a}{a}{a}", {"a": 10**20}), "1" + "0" * 20 + "1" + "0" * 20 + "1" + "0" * 20)
        self.assertEqual(self.both("{a}|{b}|{c}", {"a": -5, "b": None, "c": True}), "-5|None|True")
        self.assertEqual(self.both("{a}", {"a": 1.5}), "1.5")
        self.assertEqual(self.both("é{a}中{b}", {"a": "ü", "b": -5}), "éü中-5")

    def test_doubled_braces(self):
        self.assertEqual(self.both("{{a}}{a}}}", {"a": 2}), "{a}2}")
        self.assertEqual(self.both("{{}}", {}), "{}")

    def test_specs_and_conversions(self):
        out = self.both("{a!r}|{b!s}|{c:>5}|{d:.2f}|{e:x}", {"a": "q", "b": 3, "c": 7, "d": 1.5, "e": 255})
        self.assertEqual(out, "'q'|3|    7|1.50|ff")
        self.assertEqual(self.both("{a:{w}}", {"a": 1, "w": 5}), "    1")

    def test_trailers(self):
        self.assertEqual(self.both("{a.real}", {"a": 3}), "3")
        self.assertEqual(self.both("{a[0]}", {"a": "xy"}), "x")

    def test_other_values(self):
        self.assertEqual(self.both("{a}", {"a": StrSub("sub")}), "sub")
        self.assertEqual(self.both("{a}", {"a": [1, 2]}), "[1, 2]")
        self.assertEqual("{a}".format_map({EqKey("a"): 1}), "1")

    def test_errors(self):
        with self.assertRaises(KeyError):
            "{missing}".format_map({})
        with self.assertRaises(KeyError):
            "{missing}".format(**{"a": 1})
        with self.assertRaises(ValueError):
            "{a:d}".format_map({"a": "s"})
        with self.assertRaisesRegex(ValueError, "Single '}'"):
            "a}".format_map({"a": 1})
        with self.assertRaises(ValueError):
            "{}".format_map({"a": 1})
        with self.assertRaises(ValueError):
            "{a!x}".format_map({"a": 1})

    def test_unterminated_field_messages(self):
        cases = [
            ("{", "Single '{' encountered in format string"),
            ("x{", "Single '{' encountered in format string"),
            ("{a", "expected '}' before end of string"),
            ("{0", "expected '}' before end of string"),
            ("{a[", "expected '}' before end of string"),
            ("{a:", "unmatched '{' in format spec"),
            ("{a!r", "unmatched '{' in format spec"),
            ("{:{", "unmatched '{' in format spec"),
        ]
        for template, message in cases:
            with self.subTest(template=template):
                with self.assertRaises(ValueError) as cm:
                    template.format(a=1)
                self.assertEqual(str(cm.exception), message)

    def test_repeated_calls(self):
        for i in range(3000):
            self.assertEqual("{a}-{b}".format(**{"a": i, "b": "x"}), "%d-x" % i)
            self.assertEqual("{a}-{b}".format_map({"a": -i, "b": "y"}), "%d-y" % -i)

    def test_percent_ints(self):
        self.assertEqual("%s=%d" % ("k", -12345), "k=-12345")
        self.assertEqual("%5d|%-4d|%05d" % (42, 7, -3), "   42|7   |-0003")
        self.assertEqual("%(a)s-%(b)d" % {"a": 1, "b": -2}, "1--2")
        self.assertEqual("%r %s" % (-9, 2**70), "-9 1180591620717411303424")
        self.assertEqual("%d %i %s" % (True, False, -2**63), "1 0 -9223372036854775808")
        self.assertEqual("%.3s|%.2d" % (12345, 7), "123|07")


if __name__ == "__main__":
    unittest.main()
