"""Chains drained whole by what takes an iterable: what they give, what they
leave behind, and when each of their generators starts and ends."""

import unittest
from itertools import chain

ROUNDS = 60


class Count:
    def __init__(self, n):
        self.n = n

    def __iter__(self):
        return self

    def __next__(self):
        if self.n == 0:
            raise StopIteration
        self.n -= 1
        return self.n


class NotIterable:
    pass


def rest(c):
    out = []
    for _ in range(4):
        try:
            out.append(next(c, "end"))
        except Exception as e:
            out.append(type(e).__name__)
    return out


DRAINS = {
    "list": list,
    "tuple": lambda c: list(tuple(c)),
    "display": lambda c: [*c],
    "extend": lambda c: (lambda r: (r.extend(c), r)[1])([]),
    "iadd": lambda c: [].__iadd__(c),
    "keys": lambda c: list(dict.fromkeys(c)),
    "loop": lambda c: [x for x in c],
}


class Chains(unittest.TestCase):
    def setUp(self):
        self.log = []

    def gen(self, n, tag=""):
        self.log.append("start" + tag)
        try:
            for i in range(n):
                yield tag + str(i)
        finally:
            self.log.append("end" + tag)

    def raising(self, n):
        for i in range(n):
            yield i
        raise KeyError(n)

    def sources(self, kind):
        yield self.gen(2, "a")
        yield [1, 2]
        yield Count(2)
        yield "xy"
        yield (i * 10 for i in range(3, 5))
        yield chain(self.gen(1, "b"), [5])
        if kind == "int":
            yield 5
        if kind == "raise":
            raise ValueError("source")
        if kind == "inner":
            yield self.raising(0)
            yield self.gen(1, "after")
        if kind == "object":
            yield NotIterable()
        yield map(str, [7, 8])
        yield {}
        yield self.gen(0, "z")
        yield {"k": 2}.items()

    HEAD = ["a0", "a1", 1, 2, 1, 0, "x", "y", 30, 40, "b0", 5]
    TAIL = ["7", "8", ("k", 2)]
    LOG = ["starta", "enda", "startb", "endb"]

    def test_from_a_generator(self):
        for _ in range(ROUNDS):
            for name, drain in DRAINS.items():
                with self.subTest(drain=name):
                    self.log.clear()
                    c = chain.from_iterable(self.sources("all"))
                    got = drain(c)
                    want = self.HEAD + self.TAIL
                    if name == "keys":
                        want = list(dict.fromkeys(want))
                    self.assertEqual(got, want)
                    self.assertEqual(rest(c), ["end"] * 4)
                    self.assertEqual(self.log, self.LOG + ["startz", "endz"])

    def test_sources_that_raise(self):
        kinds = {
            "int": (TypeError, "'int' object is not iterable"),
            "raise": (ValueError, "source"),
            "inner": (KeyError, "0"),
            "object": (TypeError, "'NotIterable' object is not iterable"),
        }
        for _ in range(ROUNDS):
            for kind, (exc, text) in kinds.items():
                for name, drain in DRAINS.items():
                    with self.subTest(kind=kind, drain=name):
                        self.log.clear()
                        c = chain.from_iterable(self.sources(kind))
                        with self.assertRaises(exc) as cm:
                            drain(c)
                        self.assertEqual(str(cm.exception), text)
                        self.assertEqual(self.log, self.LOG)

    def test_what_extend_kept(self):
        for _ in range(ROUNDS * 4):
            out = ["had"]
            c = chain(self.gen(2), self.raising(2), [9])
            with self.assertRaises(KeyError):
                out.extend(c)
            self.assertEqual(out, ["had", "0", "1", 0, 1])
            self.assertEqual(rest(c), [9, "end", "end", "end"])

    def test_begun_chains(self):
        whole = ["0", "1", "q0", "q1", "q2", 1]
        for _ in range(ROUNDS):
            for skip in range(8):
                for name, drain in DRAINS.items():
                    c = chain(
                        self.gen(2), self.gen(0), self.gen(3, "q"), [1]
                    )
                    for i in range(skip):
                        next(c, None)
                    self.assertEqual(drain(c), whole[skip:])

    def test_one_at_a_time(self):
        for _ in range(ROUNDS * 4):
            self.log.clear()
            c = chain(self.gen(1, "a"), self.gen(1, "b"))
            self.assertEqual(next(c), "a0")
            self.assertEqual(self.log, ["starta"])
            self.assertEqual(next(c), "b0")
            self.assertEqual(self.log, ["starta", "enda", "startb"])
            c = None

    def test_reentered(self):
        def again():
            yield 1
            yield next(c)
            yield 2

        for _ in range(ROUNDS):
            c = chain(again(), [9])
            with self.assertRaises(ValueError):
                list(c)

    def test_nested(self):
        def walk(n):
            yield n
            if n:
                yield from chain(walk(n - 1), walk(n - 1))

        want = [3, 2, 1, 0, 0, 1, 0, 0, 2, 1, 0, 0, 1, 0, 0]
        for _ in range(ROUNDS):
            self.assertEqual(list(walk(3)), want)
            two = chain(walk(1), walk(1))
            self.assertEqual(
                list(chain(two, chain.from_iterable([walk(0)]))),
                [1, 0, 0, 1, 0, 0, 0],
            )


if __name__ == "__main__":
    unittest.main()
