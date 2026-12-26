"""Pattern calls whose results only meet a truth or None test.

Compiled code may answer `if pat.match(s):` without building the match
object; every such test, and every use that keeps the match, must give
what the full call gives, in loops long enough for every tier.
"""

import fnmatch
import re
import unittest

N = 300
WORDS = ["file_ops", "x", "argparse_ops", "Bad", "pathlib_ops", "", "y_ops"]
P = re.compile(r"[a-z]+_ops")
B = re.compile(rb"[a-z]+_ops")


class S(str):
    pass


class TestedCalls(unittest.TestCase):
    def test_if_match(self):
        for _ in range(N):
            n = 0
            for w in WORDS:
                if P.match(w):
                    n += 1
            self.assertEqual(n, 4)

    def test_not_and_none_tests(self):
        for _ in range(N):
            a = b = c = 0
            for w in WORDS:
                if not P.fullmatch(w):
                    a += 1
                if P.search(w) is None:
                    b += 1
                if P.search(w) is not None:
                    c += 1
            self.assertEqual((a, b, c), (3, 3, 4))

    def test_bound_method_in_a_local(self):
        match = P.match
        for _ in range(N):
            self.assertEqual([w for w in WORDS if match(w)],
                             ["file_ops", "argparse_ops", "pathlib_ops",
                              "y_ops"])

    def test_conditional_expression_and_assert(self):
        for _ in range(N):
            out = ["m" if P.match(w) else "-" for w in WORDS]
            self.assertEqual(out, ["m", "-", "m", "-", "m", "-", "m"])
            assert P.match("q_ops")

    def test_kept_results_are_match_objects(self):
        for _ in range(N):
            got = []
            for w in WORDS:
                m = P.match(w)
                if m:
                    got.append(m.group())
            self.assertEqual(got, ["file_ops", "argparse_ops", "pathlib_ops",
                                   "y_ops"])
            if (m := P.search("zz q_ops")) is not None:
                self.assertEqual(m.span(), (3, 8))
            self.assertIsInstance(P.match("a_ops"), re.Match)

    def test_positions_bytes_and_subclass(self):
        for _ in range(N):
            self.assertTrue(bool(P.match("xx a_ops", 3)))
            if P.match("xx a_ops", 3, 4):
                self.fail("endpos cuts the match")
            if not B.match(b"abc_ops"):
                self.fail("bytes pattern")
            if not P.match(S("abc_ops")):
                self.fail("str subclass subject")

    def test_errors(self):
        for _ in range(N):
            with self.assertRaises(TypeError):
                if P.match(b"abc_ops"):
                    pass
            with self.assertRaises(TypeError):
                if B.search("abc_ops") is None:
                    pass

    def test_fnmatch_filter(self):
        names = ["a.py", "b.txt", "c.py", "d.pyc"] * 5
        for _ in range(N):
            self.assertEqual(fnmatch.filter(names, "*.py"),
                             ["a.py", "c.py"] * 5)


if __name__ == "__main__":
    unittest.main()
