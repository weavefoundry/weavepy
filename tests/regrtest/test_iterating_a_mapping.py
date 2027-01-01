"""`mmap` objects as sequences, the last tokens of a source, and what
`sys._is_interned` says."""

import collections.abc
import io
import mmap
import sys
import tokenize
import unittest


class Mapping(unittest.TestCase):
    def setUp(self):
        self.m = mmap.mmap(-1, 4)
        self.m[:] = b"abcd"

    def test_items_are_bytes(self):
        m = self.m
        want = [b"a", b"b", b"c", b"d"]
        self.assertEqual(list(m), want)
        self.assertEqual([*m], want)
        self.assertEqual([c for c in m], want)
        a, *rest = m
        self.assertEqual((a, rest), (b"a", want[1:]))
        self.assertEqual(list(reversed(m)), want[::-1])
        self.assertEqual(max(m), b"d")
        self.assertEqual(list(zip(m, "xy")), [(b"a", "x"), (b"b", "y")])
        self.assertEqual(m[0], 97)

    def test_membership(self):
        m = self.m
        self.assertIn(b"c", m)
        for other in (97, b"bc", "a", None, b""):
            self.assertNotIn(other, m)

    def test_no_method_of_it_shows(self):
        m = self.m
        self.assertFalse(hasattr(m, "__iter__"))
        self.assertFalse(hasattr(m, "__contains__"))
        self.assertNotIsInstance(m, collections.abc.Iterable)

    def test_changes_and_the_end(self):
        m = self.m
        it = iter(m)
        self.assertEqual(next(it), b"a")
        m[1] = 120
        self.assertEqual(next(it), b"x")
        self.assertEqual(list(it), [b"c", b"d"])
        self.assertEqual(list(it), [])
        it = iter(m)
        m.close()
        self.assertRaises(ValueError, next, it)
        self.assertRaises(ValueError, list, m)

    def test_subclasses(self):
        class Plain(mmap.mmap):
            pass

        class Own(mmap.mmap):
            def __iter__(self):
                return iter("own")

        class Items(mmap.mmap):
            def __getitem__(self, i):
                if i > 2:
                    raise IndexError
                return i * 10

        for cls, want in ((Plain, [0, 0]), (Own, list("own")),
                          (Items, [0, 10, 20])):
            self.assertEqual(list(cls(-1, 2)), want, cls)


class LastTokens(unittest.TestCase):
    def tokens(self, source, extra=False):
        return list(tokenize._tokenize.TokenizerIter(
            io.StringIO(source).readline, extra_tokens=extra))

    def test_without_extra_tokens(self):
        end = (2, -1)
        for source, line in (("if a:\n  b", "  b"),
                             ("if a:\n  b\n", "  b\n")):
            self.assertEqual(
                self.tokens(source)[-2:],
                [(tokenize.DEDENT, "", end, end, line),
                 (tokenize.ENDMARKER, "", end, end, line)])
        self.assertEqual(
            self.tokens('x = """a\nb"""')[-1],
            (tokenize.ENDMARKER, "", end, end, 'b"""'))
        self.assertEqual(
            self.tokens("# c"),
            [(tokenize.ENDMARKER, "", (1, -1), (1, -1), "")])
        self.assertEqual(self.tokens(""), [])

    def test_with_extra_tokens(self):
        end = (3, 0)
        self.assertEqual(
            self.tokens("if a:\n  b\n", True)[-2:],
            [(tokenize.DEDENT, "", end, end, ""),
             (tokenize.ENDMARKER, "", end, end, "")])
        self.assertEqual(
            self.tokens("", True),
            [(tokenize.ENDMARKER, "", (1, 0), (1, 0), "")])


class Interned(unittest.TestCase):
    def test_interned(self):
        fresh = "".join(["not seen ", "before, ", str(id(self))])
        self.assertIs(sys._is_interned(fresh), False)
        kept = sys.intern(fresh)
        self.assertIs(sys._is_interned(kept), True)
        self.assertRaisesRegex(
            TypeError, "argument must be str, not int", sys._is_interned, 1)
        self.assertRaises(TypeError, sys._is_interned)

        class S(str):
            pass
        self.assertIs(sys._is_interned(S("self")), False)


if __name__ == "__main__":
    unittest.main()
