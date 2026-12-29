"""Calls of generator and coroutine functions with keywords, from hot code.

Such a call makes its generator where the call's operands are; these check
that every parameter gets the value that the call's binding says, and that a
call that doesn't fit raises what it raises elsewhere.
"""

import contextlib
import sys
import unittest

N = 1500


def three(a, b=2, c=3):
    yield a
    yield b
    yield c


def only(a, /, b, *, c=5):
    yield a, b, c


def named(a=1, *, b, c=3):
    yield a, b, c


def rest(a, **kwargs):
    yield a, sorted(kwargs.items())


def spread(*args, b=1):
    yield args, b


async def coro(a, b=2, c=3):
    return a, b, c


async def agen(a, b=2, c=3):
    yield a, b, c


class Node:
    def __init__(self, parent=None, marks=()):
        self.parent = parent
        self.marks = list(marks)

    def walk(self, name=None, deep=True):
        node = self
        while node is not None:
            for mark in node.marks:
                if name is None or mark == name:
                    yield mark
            node = node.parent if deep else None

    def names(self, name=None):
        return (mark.upper() for mark in self.walk(name=name))


class Loud:
    """Says when it goes."""

    def __init__(self, log):
        self.log = log

    def __del__(self):
        self.log.append("gone")


def run(c):
    try:
        c.send(None)
    except StopIteration as e:
        return e.value
    raise AssertionError("the coroutine waited")


class CallTests(unittest.TestCase):
    def test_places(self):
        def hot():
            out = None
            for i in range(N):
                out = (
                    list(three(a=i)),
                    list(three(i, c=1)),
                    list(three(c=i, a=1)),
                    list(three(c=i, b=0, a=1)),
                    list(three(i, 7, c=8)),
                    list(three(i, b=7, c=8)),
                )
            return out

        i = N - 1
        self.assertEqual(
            hot(),
            ([i, 2, 3], [i, 2, 1], [1, 2, i], [1, 0, i], [i, 7, 8], [i, 7, 8]),
        )

    def test_methods(self):
        node = Node(Node(Node(None, ["a", "b"]), ["a"]), ["c"])

        def hot():
            n = 0
            for _ in range(N):
                for mark in node.walk(name="a"):
                    n += 1
                for mark in node.walk(deep=False):
                    n += 10
                for mark in node.names(name="b"):
                    n += 100 if mark == "B" else 0
                for mark in node.walk(name="z"):
                    n += 1000
            return n

        self.assertEqual(hot(), 112 * N)

    def test_other_shapes(self):
        def hot():
            for i in range(N):
                out = (
                    next(only(i, i)),
                    next(only(*(i, i))),
                    next(only(*(i, i), **{"c": 1})),
                    next(named(b=i)),
                    next(named(i, c=1, b=2)),
                    next(named(**{"b": i})),
                    next(only(i, b=2)),
                    next(only(i, b=2, c=3)),
                    next(rest(a=i, b=1, c=2)),
                    next(rest(i)),
                    next(spread(i, 2, b=3)),
                    next(spread(b=i)),
                )
            return out

        i = N - 1
        self.assertEqual(
            hot(),
            (
                (i, i, 5),
                (i, i, 5),
                (i, i, 1),
                (1, i, 3),
                (i, 2, 1),
                (1, i, 3),
                (i, 2, 5),
                (i, 2, 3),
                (i, [("b", 1), ("c", 2)]),
                (i, []),
                ((i, 2), 3),
                ((), i),
            ),
        )

    def test_forwarded(self):
        def call(func, *args, **kwargs):
            return func(*args, **kwargs)

        class Made:
            def __init__(self, func, args, kwds):
                self.gen = func(*args, **kwds)

        def hot():
            for i in range(N):
                out = (
                    list(call(three, i, c=1)),
                    list(call(three, b=0, a=i)),
                    list(call(three, i, 5, 6)),
                    list(Made(three, (i,), {"c": 9, "b": 8}).gen),
                    list(Made(three, [i], {}).gen),
                    next(call(rest, i, q=1)),
                )
            return out

        i = N - 1
        self.assertEqual(
            hot(),
            (
                [i, 2, 1],
                [i, 0, 3],
                [i, 5, 6],
                [i, 8, 9],
                [i, 2, 3],
                (i, [("q", 1)]),
            ),
        )

    def test_the_mapping_is_not_kept(self):
        given = {"b": 1, "c": 2}

        def hot():
            for i in range(N):
                gen = three(i, **given)
                given["b"] = i
                out = list(gen)
                given["b"] = 1
            return out

        self.assertEqual(hot(), [N - 1, 1, 2])
        self.assertEqual(given, {"b": 1, "c": 2})

    def test_coroutines(self):
        async def caller():
            for i in range(N):
                out = (
                    await coro(i, c=1),
                    await coro(c=i, a=1),
                    [x async for x in agen(i, c=4)],
                )
            return out

        i = N - 1
        self.assertEqual(run(caller()), ((i, 2, 1), (1, 2, i), [(i, 2, 4)]))

    def test_contexts(self):
        log = []

        @contextlib.contextmanager
        def entered(name, *, loud=False):
            yield (name, loud)

        @contextlib.contextmanager
        def plain(name, loud=False):
            log.append(name)
            try:
                yield (name, loud)
            finally:
                log.pop()

        def hot():
            for i in range(N):
                with plain(name=i, loud=True) as a, plain(i) as b:
                    with entered(i, loud=1) as c:
                        out = a, b, c, len(log)
            return out

        i = N - 1
        self.assertEqual(hot(), ((i, True), (i, False), (i, 1), 2))
        self.assertEqual(log, [])

    def test_errors(self):
        calls = [
            (lambda: three(b=1), "three() missing 1 required positional argument: 'a'"),
            (lambda: three(1, a=1), "three() got multiple values for argument 'a'"),
            (
                lambda: three(1, d=1),
                "three() got an unexpected keyword argument 'd'",
            ),
            (lambda: named(1), "named() missing 1 required keyword-only argument: 'b'"),
            (
                lambda: named(1, 2),
                "named() takes from 0 to 1 positional arguments but 2 were given",
            ),
            (
                lambda: only(1, 2, 3),
                "only() takes 2 positional arguments but 3 were given",
            ),
            (
                lambda: only(a=1, b=2),
                "only() got some positional-only arguments passed as keyword "
                "arguments: 'a'",
            ),
            (
                lambda: three(*(1, 2), **{"b": 1}),
                "three() got multiple values for argument 'b'",
            ),
        ]

        def hot(call):
            for _ in range(300):
                try:
                    call()
                except TypeError as e:
                    text = str(e)
                else:
                    self.fail("nothing raised")
            return text

        for call, expected in calls:
            with self.subTest(expected):
                self.assertEqual(hot(call), expected)

    def test_defaults_that_change(self):
        def gen(a, b=1, c=2):
            yield a, b, c

        def hot():
            out = []
            for i in range(N):
                if i == N - 200:
                    gen.__defaults__ = (10, 20)
                if i == N - 100:
                    gen.__defaults__ = (30,)
                if i in (0, N - 201, N - 200, N - 101):
                    out.append(next(gen(i, c=0)))
                    out.append(next(gen(a=i)))
                elif i >= N - 100:
                    try:
                        gen(i, c=0)
                    except TypeError as e:
                        out[-1] = str(e).replace(gen.__qualname__, "gen")
                else:
                    gen(i, c=0)
            return out

        self.assertEqual(
            hot(),
            [
                (0, 1, 0),
                (0, 1, 2),
                (N - 201, 1, 0),
                (N - 201, 1, 2),
                (N - 200, 10, 0),
                (N - 200, 10, 20),
                (N - 101, 10, 0),
                "gen() missing 1 required positional argument: 'b'",
            ],
        )

    def test_keyword_defaults_that_change(self):
        def gen(a, *, b=1):
            yield a, b

        def hot():
            out = []
            for i in range(N):
                if i == N - 200:
                    gen.__kwdefaults__ = {"b": 5}
                if i == N - 100:
                    gen.__kwdefaults__ = {"b": 6}
                if i in (0, N - 201, N - 200, N - 100):
                    out.append((next(gen(a=0)), next(gen(0))))
                else:
                    gen(a=0), gen(0), gen(0, b=1)
            return out

        self.assertEqual(hot(), [((0, b), (0, b)) for b in (1, 1, 5, 6)])

    def test_arguments_leave_with_the_generator(self):
        log = []

        def hot():
            for i in range(400):
                gen = three(1, c=Loud(log))
                log.append("made")
                del gen
                log.append("end")

        hot()
        self.assertEqual(log, ["made", "gone", "end"] * 400)

    def test_a_function_that_dies_at_the_call(self):
        def make(k):
            def gen(a, b=0):
                yield a, b, k

            return gen

        def hot():
            for i in range(N):
                out = next(make(i)(1, b=2)), next(make(i)(b=3, a=1))
            return out

        self.assertEqual(hot(), ((1, 2, N - 1), (1, 3, N - 1)))

    def test_traced(self):
        seen = []

        def hot(n):
            for i in range(n):
                out = list(three(i, c=5))
            return out

        hot(N)

        def tracer(frame, event, arg):
            if frame.f_code is three.__code__:
                seen.append(event)
            return tracer

        old = sys.gettrace()
        sys.settrace(tracer)
        try:
            out = hot(2)
        finally:
            sys.settrace(old)
        self.assertEqual(out, [1, 2, 5])
        self.assertEqual(seen.count("call"), 8)


if __name__ == "__main__":
    unittest.main()
