"""Text and instances of subclasses of ``str`` in place of it: ``in``, prefixes,
formats, tables for ``translate``, and comparisons."""

import enum
import operator
import unittest


class Text(str):
    pass


class Colour(enum.StrEnum):
    RED = "red"
    ACCENT = "\xe9t\xe9"


def by_operator(item, text):
    return item in text


def by_negation(item, text):
    return not (item not in text)


def by_function(item, text):
    return operator.contains(text, item)


def by_method(item, text):
    return text.__contains__(item)


def by_slot(item, text):
    return str.__contains__(text, item)


WAYS = by_operator, by_negation, by_function, by_method, by_slot


class Membership(unittest.TestCase):
    TEXTS = "", "a", "red", "a red one", "caf\xe9 \xe9t\xe9", "\u4f60\u597d red", "\ud800red"

    def test_every_way(self):
        for way in WAYS:
            for text in self.TEXTS:
                for item in ("", "red", "one", "\xe9t\xe9", "\ud800"):
                    want = text.find(item) >= 0
                    for a in (item, Text(item)):
                        for b in (text, Text(text)):
                            with self.subTest(way=way.__name__, item=a, text=b):
                                self.assertIs(way(a, b), want)

    def test_enumeration(self):
        for way in WAYS:
            self.assertIs(way(Colour.RED, "a red one"), True)
            self.assertIs(way(Colour.RED, "a blue one"), False)
            self.assertIs(way(Colour.ACCENT, "un \xe9t\xe9"), True)
            self.assertIs(way("e", Colour.RED), True)

    def test_in_a_loop(self):
        words = [Text("ab"), "bc", Colour.RED, Text("zz")] * 500
        for text in ("abc", Text("abc")):
            self.assertEqual(sum(w in text for w in words), 1000)
            seen = 0
            for w in words:
                if w in text:
                    seen += 1
            self.assertEqual(seen, 1000)

    def test_the_rest(self):
        class Number(int):
            pass

        class Raw(bytes):
            pass

        for way in WAYS[:4]:
            self.assertIs(way(Raw(b"b"), b"abc"), True)
            self.assertIs(way(Raw(b"b"), bytearray(b"abc")), True)
            self.assertIs(way(Number(97), b"abc"), True)
            self.assertIs(way(Number(3), range(5)), True)
        for way in WAYS:
            for item in (1, None, b"a", Number(1), Raw(b"a")):
                with self.assertRaises(TypeError) as caught:
                    way(item, "abc")
                self.assertEqual(
                    str(caught.exception),
                    "'in <string>' requires string as left operand, not " + type(item).__name__,
                )

class Methods(unittest.TestCase):
    def test_prefixes(self):
        for text in "red one", Text("red one"):
            for red in "red", Text("red"), Colour.RED:
                self.assertIs(text.startswith(red), True)
                self.assertIs(text.startswith(red, 1), False)
                self.assertIs(text.startswith((red, "x")), True)
                self.assertIs(text.startswith(("x", red), 0, 2), False)
                self.assertIs((text + "red").endswith(red), True)
                self.assertIs((text + "red").endswith(red, 0, -1), False)
                self.assertIs((text + "red").endswith((red,)), True)
        self.assertIs("\ud800a".startswith(Text("\ud800")), True)
        for name in "startswith", "endswith":
            for bad, called in (1, "int"), (None, "NoneType"), (b"r", "bytes"), ([], "list"):
                for bounds in (), (0,), (20,), (5, 2):
                    with self.assertRaises(TypeError) as caught:
                        getattr("red", name)(bad, *bounds)
                    self.assertEqual(
                        str(caught.exception),
                        "%s first arg must be str or a tuple of str, not %s" % (name, called),
                    )
            with self.assertRaises(TypeError) as caught:
                getattr("red", name)((Text("x"), 1))
            self.assertEqual(
                str(caught.exception), "tuple for %s must only contain str, not int" % name
            )

    def test_formats(self):
        class Forms(enum.StrEnum):
            ONE = "a {} b {x}"

        for form in Forms.ONE, Text(Forms.ONE.value):
            self.assertEqual(form.format(1, x=2), "a 1 b 2")
            self.assertEqual(getattr(form, "format")(1, x=2), "a 1 b 2")
            self.assertEqual(str.format(form, 1, x=2), "a 1 b 2")
            self.assertEqual(list(map(Text("{}!").format, [1, 2])), ["1!", "2!"])
        for form in Text("{k}"), "{k}":
            self.assertEqual(form.format_map({"k": Colour.RED}), "red")
            self.assertEqual(str.format_map(form, {"k": 5}), "5")
        self.assertIs(type(Text("{}").format(Text("a"))), str)
        self.assertEqual(Text("\ud800{}").format(1), "\ud8001")
        for bad in 1, None, b"{}":
            with self.assertRaises(TypeError):
                str.format(bad, 1)

    def test_tables(self):
        want = {97: 120, 98: 121, 99: None}
        for of in str, Text:
            self.assertEqual(str.maketrans(of("ab"), of("xy"), of("c")), want)
            self.assertEqual("abcd".translate(str.maketrans(of("ab"), of("xy"), of("c"))), "xyd")
            self.assertEqual(str.maketrans({of("a"): "x", 98: of("y")}), {97: "x", 98: "y"})
        self.assertEqual(str.maketrans("\ud800a", "b\udc00"), {0xD800: 98, 97: 0xDC00})
        self.assertEqual(str.maketrans({True: 1, 10**30: 2}), {1: 1, 10**30: 2})
        for args, error, text in (
            ((), TypeError, "maketrans expected at least 1 argument, got 0"),
            (("a",) * 4, TypeError, "maketrans expected at most 3 arguments, got 4"),
            (("a",), TypeError, "if you give only one argument to maketrans it must be a dict"),
            ((1, "a"), TypeError, "first maketrans argument must be a string if there is a second argument"),
            (("a", 1), TypeError, "maketrans() argument 2 must be str, not int"),
            (("a", "b", None), TypeError, "maketrans() argument 3 must be str, not None"),
            (("a", "bc"), ValueError, "the first two maketrans arguments must have equal length"),
            (({"ab": 1},), ValueError, "string keys in translatetable must be of length 1"),
            (({1.5: 1},), TypeError, "keys in translate table mustbe strings or integers"),
        ):
            with self.assertRaises(error) as caught:
                str.maketrans(*args)
            self.assertEqual(str(caught.exception), text)

    def test_padding(self):
        for name in "ljust", "rjust", "center":
            for by in "*", Text("*"):
                self.assertEqual(getattr("a", name)(3, by).count("*"), 2)
            for by in "", "ab":
                with self.assertRaises(TypeError) as caught:
                    getattr("a", name)(3, by)
                self.assertEqual(
                    str(caught.exception),
                    "The fill character must be exactly one character long",
                )
            with self.assertRaises(TypeError) as caught:
                getattr("a", name)(3, 1)
            self.assertEqual(
                str(caught.exception), "The fill character must be a unicode character, not int"
            )

    def test_comparisons_by_name(self):
        for a in "a", Text("a"):
            for b in "\ud800", Text("\ud800"):
                self.assertIs(a.__eq__(b), False)
                self.assertIs(a.__ne__(b), True)
                self.assertIs(a.__lt__(b), True)
                self.assertIs(b.__ge__(a), True)
                self.assertIs(b.__eq__(Text("\ud800")), True)
            self.assertIs(a.__eq__(1), NotImplemented)
        raw, other = b"a", bytearray(b"a")
        self.assertIs(raw.__eq__(other), NotImplemented)
        self.assertIs(raw.__lt__(other), NotImplemented)
        self.assertIs(other.__eq__(raw), True)
        self.assertIs(raw == other, True)
        self.assertIs(raw != other, False)
        self.assertIs(raw <= other, True)


if __name__ == "__main__":
    unittest.main()
