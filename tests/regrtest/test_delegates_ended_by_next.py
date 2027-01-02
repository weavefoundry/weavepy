"""Generators that catch what a call of theirs raised (`next(s)` at the end
of `s`) and that another generator delegates to with `yield from`: the raise
belongs to the call, whoever resumes the chain."""

import asyncio
import types
import unittest


def ones(s):
    while True:
        try:
            v = next(s)
        except StopIteration:
            return "ended"
        yield v


def rows(s):
    while True:
        row = []
        try:
            row.append(next(s))
            row.append(next(s))
        except StopIteration:
            if row:
                yield row
            return
        yield row


def goes_on(s):
    n = 0
    while n < 3:
        try:
            v = next(s)
        except StopIteration as e:
            v = "end", e.value
            n += 1
        yield v


def finds(d, keys):
    for k in keys:
        try:
            v = d.pop(k)
        except KeyError as e:
            v = e.args
        yield v


def uncaught(s):
    try:
        while True:
            yield s.pop(0)
    finally:
        s.append("left")


def one(s):
    return (yield from s)


def two(s):
    yield "first"
    r = yield from s
    yield "then", r


def deep(s):
    yield from one(one(s))


def loop(s):
    out = []
    for v in s:
        out.append(v)
    return out


def by_next(s):
    out = []
    while True:
        v = next(s, loop)
        if v is loop:
            return out
        out.append(v)


def by_dunder(s):
    out = []
    step = s.__next__
    try:
        while True:
            out.append(step())
    except StopIteration:
        return out


def by_send(s):
    out = []
    try:
        while True:
            out.append(s.send(None))
    except StopIteration:
        return out


def relayed(s):
    for v in s:
        yield v


def by_relay(s):
    return loop(relayed(relayed(s)))


def by_delegate(s):
    return loop(one(s))


DRIVERS = [loop, by_next, by_dunder, by_send, by_relay, by_delegate, list]


class TestDelegatesEndedByNext(unittest.TestCase):

    def each(self, make, want, n=250):
        for drive in DRIVERS:
            with self.subTest(drive=drive.__name__):
                for _ in range(n):
                    self.assertEqual(drive(make()), want)

    def test_return_at_the_end(self):
        self.each(lambda: one(ones(iter([1, 2, 3]))), [1, 2, 3])
        self.each(lambda: two(ones(iter([1, 2]))),
                  ["first", 1, 2, ("then", "ended")])
        self.each(lambda: deep(ones(iter("ab"))), ["a", "b"])

    def test_rows(self):
        self.each(lambda: one(rows(iter(range(5)))), [[0, 1], [2, 3], [4]])
        self.each(lambda: deep(rows(iter(range(4)))), [[0, 1], [2, 3]])

    def test_goes_on_after_the_raise(self):
        self.each(lambda: one(goes_on(iter([7]))), [7] + [("end", None)] * 3)
        self.each(lambda: two(goes_on(iter(()))),
                  ["first"] + [("end", None)] * 3 + [("then", None)])

    def test_other_calls(self):
        self.each(lambda: one(finds({1: 2, 3: 4}, (1, 1, 3, 5))),
                  [2, (1,), 4, (5,)])

    def test_raise_leaves_the_chain(self):
        for drive in DRIVERS:
            with self.subTest(drive=drive.__name__):
                for _ in range(250):
                    s = [1, 2]
                    g = deep(uncaught(s))
                    with self.assertRaisesRegex(IndexError,
                                                "pop from empty list"):
                        drive(g)
                    self.assertEqual(s, ["left"])
                    self.assertIsNone(g.gi_frame)

    def test_the_traceback_names_the_call(self):
        def lines(e):
            tb = e.__traceback__
            names = []
            while tb:
                names.append((tb.tb_frame.f_code.co_name,
                              tb.tb_lineno - tb.tb_frame.f_code.co_firstlineno))
                tb = tb.tb_next
            return names

        for _ in range(250):
            try:
                for v in one(uncaught([1, 2])):
                    pass
            except IndexError as e:
                got = lines(e)[1:]
        self.assertEqual(got, [("one", 1), ("uncaught", 3)])

    def test_awaits(self):
        @types.coroutine
        def step(s):
            while True:
                try:
                    v = next(s)
                except StopIteration:
                    return "done"
                yield v

        async def inner(s):
            return await step(s)

        async def outer(s):
            return await inner(s), 1

        for _ in range(300):
            c = outer(iter([1, 2]))
            got = []
            try:
                while True:
                    got.append(c.send(None))
            except StopIteration as e:
                self.assertEqual(e.value, ("done", 1))
            self.assertEqual(got, [1, 2])

        async def under_a_loop():
            return [await outer(iter([None] * 3)) for _ in range(100)]

        self.assertEqual(asyncio.run(under_a_loop()), [("done", 1)] * 100)


if __name__ == "__main__":
    unittest.main()
