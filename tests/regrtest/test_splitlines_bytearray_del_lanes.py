"""`str.splitlines` over ASCII text read a word at a time (every break
kind, `keepends`, breaks at and across word edges, a line with no break
giving the string itself), and `del buf[i]` of a bytearray in compiled
code (negative and out-of-range indexes, a live memoryview's export)."""

import unittest

N = 2000

BREAKS = ["\n", "\r", "\r\n", "\x0b", "\x0c", "\x1c", "\x1d", "\x1e"]


def reference(s, keepends=False):
    out, start, i = [], 0, 0
    while i < len(s):
        c = s[i]
        if c in "\n\r\x0b\x0c\x1c\x1d\x1e\x85  ":
            end = i + 1
            if c == "\r" and s[i + 1 : i + 2] == "\n":
                end = i + 2
            out.append(s[start : end if keepends else i])
            start = i = end
        else:
            i += 1
    if start < len(s):
        out.append(s[start:])
    return out


class SplitlinesTests(unittest.TestCase):
    def test_every_break_at_every_offset(self):
        for br in BREAKS:
            for k in range(0, 20):
                for tail in ("", "z", "tail text!"):
                    s = "x" * k + br + tail
                    self.assertEqual(s.splitlines(), reference(s), repr(s))
                    self.assertEqual(s.splitlines(True), reference(s, True), repr(s))

    def test_mixed_and_controls(self):
        cases = [
            "",
            "\n",
            "\n\n",
            "a\r\n\r\nb",
            "tab\there\x07bell\x1fus",
            "\x00nul\x01\x1b[0m",
            "line one\nline two\rline three\r\n",
            "x" * 64 + "\n" + "y" * 63,
            "\x1f\x1c" * 9,
        ]
        for _ in range(N // 100):
            for s in cases:
                self.assertEqual(s.splitlines(), reference(s), repr(s))
                self.assertEqual(s.splitlines(keepends=True), reference(s, True), repr(s))

    def test_one_line_is_the_string(self):
        s = "a single line of plain ascii text"
        for _ in range(N):
            parts = s.splitlines()
            self.assertEqual(parts, [s])
        self.assertIs(s.splitlines()[0], s)
        self.assertEqual("".splitlines(), [])

    def test_non_ascii(self):
        for s in ("é\nü", "a\x85b", "a b c", "日本\r\n語"):
            self.assertEqual(s.splitlines(), reference(s))
            self.assertEqual(s.splitlines(True), reference(s, True))

    def test_subclass(self):
        class S(str):
            pass

        parts = S("ab\ncd").splitlines()
        self.assertEqual(parts, ["ab", "cd"])
        self.assertIs(type(S("one").splitlines()[0]), str)


class BytearrayDelTests(unittest.TestCase):
    def test_del_index(self):
        ba = bytearray(b"abcdef")
        for _ in range(N):
            ba.extend(b"x")
            del ba[-1]
        self.assertEqual(ba, bytearray(b"abcdef"))
        for _ in range(N // 100):
            b2 = bytearray(b"012345")
            del b2[0]
            del b2[-2]
            del b2[2]
            self.assertEqual(b2, bytearray(b"125"))

    def test_out_of_range(self):
        ba = bytearray(b"ab")
        for _ in range(N // 100):
            with self.assertRaises(IndexError):
                del ba[5]
            with self.assertRaises(IndexError):
                del ba[-3]
        self.assertEqual(ba, bytearray(b"ab"))

    def test_export(self):
        ba = bytearray(b"abc")
        for _ in range(N // 100):
            m = memoryview(ba)
            with self.assertRaises(BufferError):
                del ba[0]
            m.release()
        del ba[0]
        self.assertEqual(ba, bytearray(b"bc"))


if __name__ == "__main__":
    unittest.main()
