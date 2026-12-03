"""Generators whose loops unpack each item (`for k, v in pairs: yield ...`).

A body that unpacks takes the same in-place resume from a `for` loop as
one that doesn't. Exact tuples and lists unpack in the step; anything
else (a namedtuple with its own `__iter__`, an object, a generator, a
wrong length) is finished by the general resume, with CPython's results,
errors and release order. A body that calls at every step, which no
in-place step runs, still gives the same results.
"""

import collections
import sys
import unittest

N = 400
PAIRS = [(i, str(i)) for i in range(12)]
NT = collections.namedtuple("NT", "a b")


class It:
    def __init__(self, a, b):
        self.a, self.b = a, b

    def __iter__(self):
        return iter((self.a, self.b))


class Tracked:
    log = []

    def __init__(self, n):
        self.n = n

    def __del__(self):
        Tracked.log.append(self.n)


def swapped(ps):
    for a, b in ps:
        yield b, a


def second(ps):
    for a, b in ps:
        yield b


def items(d):
    for k, v in d.items():
        yield k, v


def numbered(xs):
    for i, x in enumerate(xs):
        yield i, x


def zipped(xs, ys):
    for x, y in zip(xs, ys):
        yield x + y


def triples(ts):
    for a, b, c in ts:
        yield a + b + c


def inner(xs):
    for x in xs:
        a, b = x
        yield a
        yield b


def caught(ps):
    for p in ps:
        try:
            a, b = p
        except (ValueError, TypeError) as e:
            yield type(e).__name__
        else:
            yield a + b


def helper(x):
    return x + 1


def calling(xs):
    for x in xs:
        yield helper(x)


def formatting(xs):
    for x in xs:
        yield str(x)


def drive(g):
    out = []
    try:
        for v in g:
            out.append(v)
    except Exception as e:
        out.append((type(e).__name__, str(e)))
    return out


def repeat(f, n=N):
    last = None
    for _ in range(n):
        last = f()
    return last


class UnpackingBodies(unittest.TestCase):
    def test_tuples_lists_and_views(self):
        self.assertEqual(repeat(lambda: drive(swapped(PAIRS))), [(b, a) for a, b in PAIRS])
        self.assertEqual(repeat(lambda: drive(second(PAIRS))), [b for _, b in PAIRS])
        lists = [[i, i + 1] for i in range(12)]
        self.assertEqual(repeat(lambda: drive(swapped(lists))), [(i + 1, i) for i in range(12)])
        d = dict(PAIRS)
        self.assertEqual(repeat(lambda: drive(items(d))), PAIRS)
        self.assertEqual(repeat(lambda: drive(numbered("abc"))), [(0, "a"), (1, "b"), (2, "c")])
        self.assertEqual(repeat(lambda: drive(zipped(range(5), range(5, 10)))), [5, 7, 9, 11, 13])
        ts = [(i, i, i) for i in range(6)]
        self.assertEqual(repeat(lambda: drive(triples(ts))), [0, 3, 6, 9, 12, 15])
        self.assertEqual(repeat(lambda: drive(inner(PAIRS[:2]))), [0, "0", 1, "1"])

    def test_other_iterables_unpack_through_the_general_resume(self):
        def mixed():
            ms = [
                (1, 2),
                [3, 4],
                NT(5, 6),
                It(7, 8),
                "ab",
                {1: 2, 3: 4}.keys(),
                range(2),
                (x for x in (9, 10)),
            ]
            return drive(swapped(ms))

        want = [(2, 1), (4, 3), (6, 5), (8, 7), ("b", "a"), (3, 1), (1, 0), (10, 9)]
        self.assertEqual(repeat(mixed), want)

    def test_wrong_shapes_raise_where_they_are_met(self):
        for bad, message in [
            ((1,), "not enough values to unpack (expected 2, got 1)"),
            ((1, 2, 3), "too many values to unpack (expected 2, got 3)"),
            ([1], "not enough values to unpack (expected 2, got 1)"),
            ("abc", "too many values to unpack (expected 2)"),
        ]:
            for at in (0, 5, 11):
                repeat(lambda: drive(swapped(PAIRS)), 100)
                ps = list(PAIRS)
                ps[at] = bad
                want = [(b, a) for a, b in PAIRS[:at]] + [("ValueError", message)]
                self.assertEqual(drive(swapped(ps)), want, (bad, at))
        ps = list(PAIRS)
        ps[4] = 5
        got = drive(swapped(ps))
        self.assertEqual(got[:4], [(b, a) for a, b in PAIRS[:4]])
        self.assertEqual(got[4][0], "TypeError")

    def test_errors_caught_in_the_body(self):
        def run(at, bad):
            ps = [(i, i) for i in range(8)]
            ps[at] = bad
            return drive(caught(ps))

        self.assertEqual(repeat(lambda: run(0, (1,)), 60), ["ValueError", 2, 4, 6, 8, 10, 12, 14])
        self.assertEqual(repeat(lambda: run(5, None), 60), [0, 2, 4, 6, 8, "TypeError", 12, 14])
        self.assertEqual(repeat(lambda: run(7, (1, 2, 3)), 60), [0, 2, 4, 6, 8, 10, 12, "ValueError"])

    def test_next_send_throw_and_close(self):
        def manual():
            g = swapped(PAIRS)
            out = [next(g), next(g), g.send(None)]
            try:
                g.throw(KeyError("k"))
            except KeyError as e:
                out.append(str(e))
            out.append(list(g))
            g2 = second(PAIRS)
            out.append(next(g2))
            g2.close()
            out.append(list(g2))
            return out

        want = [("0", 0), ("1", 1), ("2", 2), "'k'", [], "0", []]
        self.assertEqual(repeat(manual), want)

    def test_native_consumers(self):
        self.assertEqual(repeat(lambda: list(second(PAIRS))), [b for _, b in PAIRS])
        self.assertEqual(repeat(lambda: sum(zipped(range(50), range(50)))), 2450)
        self.assertEqual(repeat(lambda: tuple(numbered("xy"))), ((0, "x"), (1, "y")))
        self.assertEqual(repeat(lambda: dict(items({1: 2, 3: 4}))), {1: 2, 3: 4})
        self.assertEqual(repeat(lambda: ",".join(second(PAIRS[:4]))), "0,1,2,3")
        self.assertEqual(
            repeat(lambda: [v for v in second(swapped(swapped(PAIRS)))]),
            [b for _, b in PAIRS],
        )

    def test_unpacked_values_are_released_in_order(self):
        def owned():
            Tracked.log.clear()

            def src():
                for i in range(5):
                    yield (Tracked(i), i)

            out = []
            for b in second(src()):
                out.append((b, list(Tracked.log)))
            return out

        want = [(0, []), (1, [0]), (2, [0, 1]), (3, [0, 1, 2]), (4, [0, 1, 2, 3])]
        self.assertEqual(repeat(owned), want)

    def test_a_pair_changed_while_suspended(self):
        def mutated():
            ps = [[i, i + 1] for i in range(6)]
            out = []
            try:
                for b, a in swapped(ps):
                    out.append((a, b))
                    if a == 2:
                        ps[3].append(99)
            except ValueError as e:
                out.append(str(e))
            return out

        want = [(0, 1), (1, 2), (2, 3), "too many values to unpack (expected 2, got 3)"]
        self.assertEqual(repeat(mutated, 100), want)

    def test_tracing_sees_every_resume(self):
        repeat(lambda: drive(swapped(PAIRS)))
        events = []

        def tracer(frame, event, arg):
            if frame.f_code is swapped.__code__:
                events.append((event, frame.f_lineno - frame.f_code.co_firstlineno))
            return tracer

        sys.settrace(tracer)
        try:
            got = drive(swapped(PAIRS[:3]))
        finally:
            sys.settrace(None)
        self.assertEqual(got, [("0", 0), ("1", 1), ("2", 2)])
        first = [("call", 0), ("line", 1), ("line", 2), ("return", 2)]
        later = [("call", 2), ("line", 1), ("line", 2), ("return", 2)]
        last = [("call", 2), ("line", 1), ("return", 1)]
        self.assertEqual(events, first + later * 2 + last)
        self.assertEqual(repeat(lambda: drive(swapped(PAIRS))), [(b, a) for a, b in PAIRS])

    def test_suspended_frames_are_inspectable(self):
        def frames():
            g = numbered("abc")
            out = []
            for i, x in g:
                frame = g.gi_frame
                out.append((frame.f_lineno - g.gi_code.co_firstlineno, sorted(frame.f_locals)))
            out.append(g.gi_frame)
            return out

        want = [(2, ["i", "x", "xs"])] * 3 + [None]
        self.assertEqual(repeat(frames), want)


class BodiesNoStepRuns(unittest.TestCase):
    def test_bodies_that_call(self):
        xs = list(range(20))
        self.assertEqual(repeat(lambda: drive(calling(xs))), [x + 1 for x in xs])
        self.assertEqual(repeat(lambda: drive(formatting(xs))), [str(x) for x in xs])
        self.assertEqual(repeat(lambda: list(calling(xs))), [x + 1 for x in xs])
        self.assertEqual(repeat(lambda: sum(calling(xs))), 210)

    def test_a_call_that_raises(self):
        def run():
            return drive(calling([1, 2, "x", 4]))

        got = repeat(run, 100)
        self.assertEqual(got[:2], [2, 3])
        self.assertEqual(got[2][0], "TypeError")
        self.assertEqual(len(got), 3)

    def test_next_and_send(self):
        def manual():
            g = calling([1, 2, 3])
            out = [next(g), g.send(None)]
            g.close()
            out.append(next(g, "done"))
            return out

        self.assertEqual(repeat(manual), [2, 3, "done"])


if __name__ == "__main__":
    unittest.main()
