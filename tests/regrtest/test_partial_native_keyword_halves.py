"""functools.partial over a native function with stored keywords.

A partial that stores keywords for a builtin function or a bound native
method (partial(round, ndigits=2), partial(sorted, key=len),
partial(s.split, sep=",")) binds them to the function's parameters by
name. These tests pin the answers, the errors, and the keyword rules
whether the call runs in a hot loop or once.
"""

import functools
import unittest

N = 300


def loop(f, *args):
    out = None
    for _ in range(N):
        out = f(*args)
    return out


class Key:
    def __init__(self):
        self.calls = 0

    def __call__(self, x):
        self.calls += 1
        return -x


class Num:
    def __init__(self, v):
        self.v = v

    def __round__(self, ndigits=None):
        return ("round", self.v, ndigits)


class PartialNativeKeywordTests(unittest.TestCase):
    def test_round(self):
        r2 = functools.partial(round, ndigits=2)
        self.assertEqual(loop(r2, 3.14159), 3.14)
        self.assertEqual(loop(r2, 7), 7)
        self.assertIs(type(loop(r2, 7)), int)
        self.assertEqual(loop(r2, Num(5)), ("round", 5, 2))
        rn = functools.partial(round, ndigits=None)
        self.assertEqual(loop(rn, 2.5), 2)
        self.assertIs(type(loop(rn, 2.5)), int)

    def test_round_errors(self):
        r2 = functools.partial(round, ndigits=2)
        for _ in range(N):
            with self.assertRaises(TypeError):
                r2("x")
        bad = functools.partial(round, ndigits="2")
        for _ in range(N):
            with self.assertRaises(TypeError):
                bad(1.5)
        # A positional fills the keyword's parameter too.
        for _ in range(N):
            with self.assertRaises(TypeError):
                r2(1.5, 3)
        unknown = functools.partial(round, digits=2)
        for _ in range(N):
            with self.assertRaises(TypeError):
                unknown(1.5)

    def test_sorted_min_max(self):
        words = ["ccc", "a", "bb"]
        self.assertEqual(loop(functools.partial(sorted, key=len), words), ["a", "bb", "ccc"])
        self.assertEqual(
            loop(functools.partial(sorted, reverse=True), [2, 3, 1]), [3, 2, 1]
        )
        self.assertEqual(
            loop(functools.partial(sorted, key=len, reverse=True), words),
            ["ccc", "bb", "a"],
        )
        self.assertEqual(loop(functools.partial(max, default=0), []), 0)
        self.assertEqual(loop(functools.partial(max, default=0), [4, 9]), 9)
        self.assertEqual(loop(functools.partial(min, default="none"), ()), "none")
        self.assertEqual(loop(functools.partial(max, key=len), words), "ccc")
        empty = functools.partial(max, key=len)
        for _ in range(N):
            with self.assertRaises(ValueError):
                empty([])

    def test_python_key_runs(self):
        key = Key()
        srt = functools.partial(sorted, key=key)
        self.assertEqual(loop(srt, [1, 3, 2]), [3, 2, 1])
        self.assertEqual(key.calls, 3 * N)
        key = Key()
        mx = functools.partial(max, key=key, default=None)
        self.assertEqual(loop(mx, [1, 3, 2]), 1)
        self.assertEqual(key.calls, 3 * N)

    def test_bound_methods(self):
        s = "a,b,,c"
        split = functools.partial(s.split, sep=",")
        self.assertEqual(loop(split), ["a", "b", "", "c"])
        once = functools.partial(s.split, sep=",", maxsplit=1)
        self.assertEqual(loop(once), ["a", "b,,c"])
        lines = functools.partial("x\ny\n".splitlines, keepends=True)
        self.assertEqual(loop(lines), ["x\n", "y\n"])
        enc = functools.partial("caf\u00e9".encode, encoding="latin-1")
        self.assertEqual(loop(enc), b"caf\xe9")
        dec = functools.partial(b"\xff".decode, errors="replace")
        self.assertEqual(loop(dec), "\ufffd")
        to = functools.partial((258).to_bytes, 2, byteorder="little")
        self.assertEqual(loop(to), b"\x02\x01")

    def test_unbound_methods(self):
        split = functools.partial(str.split, sep=",")
        self.assertEqual(loop(split, "a,b"), ["a", "b"])

        class S(str):
            pass

        self.assertEqual(loop(split, S("x,y")), ["x", "y"])
        for _ in range(N):
            with self.assertRaises(TypeError):
                split(b"a,b")
        to = functools.partial(int.to_bytes, length=2, byteorder="big")
        self.assertEqual(loop(to, 258), b"\x01\x02")

    def test_type_method_keyword_calls(self):
        out = []
        for _ in range(N):
            out = [
                str.split("a,b", sep=","),
                str.rsplit("a,b,c", sep=",", maxsplit=1),
                str.splitlines("x\ny", keepends=True),
                str.encode("abc", encoding="ascii"),
                int.to_bytes(258, length=2, byteorder="big"),
                int.to_bytes(True, length=1, byteorder="big"),
            ]
        self.assertEqual(
            out,
            [["a", "b"], ["a,b", "c"], ["x\n", "y"], b"abc", b"\x01\x02", b"\x01"],
        )
        xs = [3, 1, 2]
        for _ in range(N):
            list.sort(xs, reverse=True)
        self.assertEqual(xs, [3, 2, 1])

        class S(str):
            pass

        for _ in range(N):
            out = str.split(S("p,q"), sep=",")
        self.assertEqual(out, ["p", "q"])

    def test_type_method_receiver_errors(self):
        for _ in range(N):
            with self.assertRaises(TypeError):
                str.split(b"a,b", sep=",")
            with self.assertRaises(TypeError):
                str.split(sep=",")
            with self.assertRaises(TypeError):
                bytes.decode(bytearray(b"x"), errors="strict")
            with self.assertRaises(TypeError):
                bytearray.decode(b"x", errors="strict")
            with self.assertRaises(TypeError):
                list.sort((3, 1), reverse=True)
            with self.assertRaises(TypeError):
                int.to_bytes(1.5, length=1, byteorder="big")
            with self.assertRaises(TypeError):
                str.split("a", sep=",", bogus=1)
        self.assertEqual(bytes.decode(b"x", errors="strict"), "x")
        self.assertEqual(bytearray.decode(bytearray(b"y"), errors="strict"), "y")

    def test_method_errors(self):
        split = functools.partial("a b".split, sep="")
        for _ in range(N):
            with self.assertRaises(ValueError):
                split()
        bad = functools.partial("a b".split, separator=",")
        for _ in range(N):
            with self.assertRaises(TypeError):
                bad()
        dec = functools.partial(b"\xff".decode, errors="strict")
        for _ in range(N):
            with self.assertRaises(UnicodeDecodeError):
                dec()

    def test_call_keywords_override(self):
        r2 = functools.partial(round, ndigits=2)
        out = None
        for _ in range(N):
            out = r2(3.14159, ndigits=3)
        self.assertEqual(out, 3.142)
        split = functools.partial("a,b,c".split, sep=",")
        for _ in range(N):
            out = split(maxsplit=1)
        self.assertEqual(out, ["a", "b,c"])

    def test_keywords_mutated(self):
        r = functools.partial(round, ndigits=2)
        self.assertEqual(loop(r, 1.23456), 1.23)
        r.keywords["ndigits"] = 3
        self.assertEqual(loop(r, 1.23456), 1.235)
        r.keywords.clear()
        self.assertEqual(loop(r, 1.6), 2)
        r.keywords["bogus"] = 1
        for _ in range(N):
            with self.assertRaises(TypeError):
                r(1.6)

    def test_interpreted_caller(self):
        # A module-level loop, run before any function is hot.
        r2 = functools.partial(round, ndigits=1)
        srt = functools.partial(sorted, key=len)
        got = [(r2(i / 7), srt(["bb", "a"])) for i in range(N)]
        self.assertEqual(got[3], (0.4, ["a", "bb"]))
        self.assertEqual(len(got), N)

    def test_in_map(self):
        r2 = functools.partial(round, ndigits=1)
        self.assertEqual(list(map(r2, [1.26, 2.31, 3.0] * 100))[:3], [1.3, 2.3, 3.0])


if __name__ == "__main__":
    unittest.main()
