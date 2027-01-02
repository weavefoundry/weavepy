"""Generator expressions that call `str()` on each item or read a property
of it, as `''.join(str(x) for x in parts)` and `all(p.ok for p in parts)`
do: `str(s)` of an exact string is the string, of a `str` subclass its
plain text, and a property stays ahead of every other read of its name
when classes, getters and instances change under a warm site."""

import enum
import unittest

N = 1500


class Term(str):
    kind = "term"

    @property
    def value(self):
        return self


class Shout(str):
    def __str__(self):
        return self.upper()


class Color(enum.StrEnum):
    RED = "red"


class Mixed(str, enum.Enum):
    A = "a"


class Named:
    def __init__(self, name):
        self.name = name

    def __str__(self):
        return self.name


class StrOfItems(unittest.TestCase):
    def test_exact_strings_are_themselves(self):
        strs = ["a%d" % i for i in range(8)]
        for _ in range(N):
            self.assertEqual("".join(str(x) for x in strs), "a0a1a2a3a4a5a6a7")
        got = [str(x) for x in strs]
        self.assertTrue(all(a is b for a, b in zip(got, strs)))
        got = list(str(x) for x in strs)
        self.assertTrue(all(a is b for a, b in zip(got, strs)))

    def test_str_subclass_items(self):
        terms = [Term("t%d" % i) for i in range(8)]
        for _ in range(N):
            self.assertEqual("".join(str(x) for x in terms), "t0t1t2t3t4t5t6t7")
        got = [str(x) for x in terms]
        self.assertEqual({type(x) for x in got}, {str})
        self.assertEqual(got, ["t%d" % i for i in range(8)])
        self.assertEqual({type(x) for x in terms}, {Term})

    def test_mixed_items(self):
        items = ["s", Term("t"), Shout("loud"), Color.RED, Mixed.A, Named("n"), 7, 2.5, None, b"b"]
        want = ["s", "t", "LOUD", "red", "Mixed.A", "n", "7", "2.5", "None", "b'b'"]
        for _ in range(N):
            self.assertEqual([str(x) for x in items], want)
        self.assertEqual("|".join(str(x) for x in items), "|".join(want))

    def test_class_gains_and_loses_str(self):
        class Word(str):
            pass

        words = [Word("w%d" % i) for i in range(4)]

        def text():
            return "".join(str(w) for w in words)

        for _ in range(N):
            self.assertEqual(text(), "w0w1w2w3")
        Word.__str__ = lambda self: "<" + self.lower() + ">"
        for _ in range(N):
            self.assertEqual(text(), "<w0><w1><w2><w3>")
        del Word.__str__
        self.assertEqual(text(), "w0w1w2w3")
        Word.__repr__ = lambda self: "R"
        self.assertEqual(text(), "w0w1w2w3")

    def test_shadowed_str(self):
        def text(items, str=lambda x: "!"):
            return "".join(str(x) for x in items)

        for _ in range(50):
            self.assertEqual(text(["a", "b"]), "!!")

    def test_nested_token_lists(self):
        class Tokens(list):
            def __str__(self):
                return "".join(str(x) for x in self)

            @property
            def value(self):
                return "".join(x.value for x in self if x.value)

        tree = Tokens([Tokens([Tokens([Term("a"), Term("b")]), Term("@")]), Tokens([Term("c")]), Term("")])
        for _ in range(N):
            self.assertEqual(str(tree), "ab@c")
            self.assertEqual(tree.value, "ab@c")
        tree[0][0].append(Term("z"))
        self.assertEqual((str(tree), tree.value), ("abz@c", "abz@c"))


class Part:
    def __init__(self, v):
        self.v = v

    @property
    def val(self):
        return self.v

    @property
    def me(self):
        return self


class Field:
    def __init__(self, v):
        self.val = v


class PropertyItems(unittest.TestCase):
    def test_reads(self):
        parts = [Part("p%d" % i) for i in range(8)]
        for _ in range(N):
            self.assertEqual("".join(p.val for p in parts), "p0p1p2p3p4p5p6p7")
            self.assertTrue(all(p.val for p in parts))
            self.assertTrue(all(p.me is p for p in parts))

    def test_property_and_field_at_one_site(self):
        items = [Part("a"), Field("b"), Part("c"), Field("d")] * 2

        def text():
            return "".join(x.val for x in items)

        for _ in range(N):
            self.assertEqual(text(), "abcdabcd")

    def test_instance_dict_does_not_shadow(self):
        parts = [Part("x") for _ in range(4)]
        for _ in range(N):
            self.assertEqual([p.val for p in parts], ["x"] * 4)
        parts[2].__dict__["val"] = "shadow"
        for _ in range(50):
            self.assertEqual([p.val for p in parts], ["x"] * 4)
            self.assertEqual("".join(p.val for p in parts), "xxxx")

    def test_getter_and_class_changes(self):
        class Own:
            def __init__(self, v):
                self.v = v

            @property
            def val(self):
                return self.v

        items = [Own("a"), Own("b")]

        def text():
            return "".join(x.val for x in items)

        for _ in range(N):
            self.assertEqual(text(), "ab")
        Own.val = property(lambda self: self.v.upper())
        for _ in range(N):
            self.assertEqual(text(), "AB")

        def loops(self):
            out = ""
            for ch in self.v:
                out += ch * 2
            return out

        Own.val = property(loops)
        for _ in range(N):
            self.assertEqual(text(), "aabb")
        Own.val = "plain"
        self.assertEqual(text(), "plainplain")
        items[0].val = "own"
        self.assertEqual(text(), "ownplain")
        del Own.val
        with self.assertRaises(AttributeError):
            text()

    def test_getter_that_raises(self):
        class Maybe:
            def __init__(self, v):
                self.v = v

            @property
            def val(self):
                if self.v is None:
                    raise AttributeError("unset")
                return self.v

            def __getattr__(self, name):
                return "fallback"

        items = [Maybe("a"), Maybe("b"), Maybe("c")]

        def text():
            return "".join(x.val for x in items)

        for _ in range(N):
            self.assertEqual(text(), "abc")
        items[1].v = None
        for _ in range(50):
            self.assertEqual(text(), "afallbackc")

    def test_receivers_released(self):
        log = []

        class Temp:
            def __init__(self, i):
                self.i = i

            @property
            def val(self):
                return self.i

            def __del__(self):
                log.append(self.i)

        def run(n):
            t = 0
            for i in range(n):
                t += Temp(i).val
                if len(log) != i + 1:
                    return ("late", i, len(log))
            return t

        self.assertEqual(run(N), N * (N - 1) // 2)
        self.assertEqual(sum(Temp(i).val for i in range(100, 110)), 1045)


if __name__ == "__main__":
    unittest.main()
