"""`sep.join(map(d.__getitem__, it))` joined in place by compiled code.

When every remaining item of a `bytes`, tuple or list source is a key the
dict holds with an exact `str` value, the join runs in place and the map
ends drained. Each case runs hot and must agree with CPython: `quote`,
dict subclasses whose `__missing__` serves a miss, values `join` rejects,
the map and its source after the join, a source list held elsewhere,
`bytearray` and `str` subclass values, and a Python `__getitem__`.
"""

import unittest
import urllib.parse

N = 2000


class Quoter(dict):
    def __missing__(self, b):
        res = chr(b) if b < 128 else "%{:02X}".format(b)
        self[b] = res
        return res


class Loud(dict):
    def __getitem__(self, k):
        return "<" + dict.__getitem__(self, k) + ">"


class S(str):
    pass


class JoinMapGetitemInPlaceTests(unittest.TestCase):
    def test_quote(self):
        def run():
            out = None
            for i in range(N):
                out = (
                    urllib.parse.quote("a b/c?d"),
                    urllib.parse.quote("café & crème", safe=""),
                    urllib.parse.quote_plus("x y+z"),
                )
            return out

        self.assertEqual(
            run(), ("a%20b/c%3Fd", "caf%C3%A9%20%26%20cr%C3%A8me", "x+y%2Bz")
        )

    def test_missing_fills_then_hits(self):
        def run():
            out = []
            for i in range(N):
                q = Quoter()
                if i % 2:
                    q.update({97: "a", 98: "b"})
                out.append("".join(map(q.__getitem__, b"abc")))
                out.append(len(q))
            return out[:4]

        self.assertEqual(run(), ["abc", 3, "abc", 3])

    def test_map_drained_after_join(self):
        table = {1: "x", 2: "y"}

        def run():
            out = None
            for i in range(N):
                src = [1, 2, 1]
                it = iter(src)
                m = map(table.__getitem__, it)
                s = "-".join(m)
                src.append(2)
                out = (s, list(m), next(it, "end"), list(src))
            return out

        self.assertEqual(run(), ("x-y-x", [], "end", [1, 2, 1, 2]))

    def test_partly_consumed_source(self):
        table = {i: str(i) for i in range(10)}

        def run():
            out = None
            for i in range(N):
                m = map(table.__getitem__, (3, 4, 5, 6))
                first = next(m)
                out = (first, ",".join(m))
            return out

        self.assertEqual(run(), ("3", "4,5,6"))

    def test_rejected_values_and_misses(self):
        ints = {1: 1, 2: 2}
        strs = {1: "a"}

        def run():
            errs = 0
            for i in range(N):
                try:
                    "".join(map(ints.__getitem__, b"\x01\x02"))
                except TypeError:
                    errs += 1
                try:
                    "".join(map(strs.__getitem__, b"\x01\x02"))
                except KeyError:
                    errs += 1
            return errs

        self.assertEqual(run(), 2 * N)

    def test_other_shapes(self):
        sub = {1: S("s"), 2: "t"}
        loud = Loud({1: "a", 2: "b"})
        plain = {1: "a", 2: "b"}

        def run():
            out = None
            for i in range(N):
                out = (
                    "".join(map(sub.__getitem__, (1, 2))),
                    "".join(map(loud.__getitem__, [1, 2])),
                    "".join(map(plain.__getitem__, bytearray(b"\x01\x02"))),
                    "".join(map(plain.__getitem__, [])),
                    "+".join(map(plain.__getitem__, b"\x02")),
                )
            return out

        self.assertEqual(run(), ("st", "<a><b>", "ab", "", "b"))


if __name__ == "__main__":
    unittest.main()
