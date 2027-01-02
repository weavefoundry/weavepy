"""`await f(...)` of a coroutine function that takes `*args`.

A compiled `await` runs a coroutine function's body directly when it can;
that now covers bodies with a `*args` parameter (an
`async def __aexit__(self, *exc)`), whose surplus arguments are packed as
the frame is bound. These tests pin the binding (the tuple, defaults, no
surplus), suspensions and errors inside such a body, and the `async with`
protocol through it.
"""

import unittest

N = 3000


class Suspend:
    def __init__(self, tag):
        self.tag = tag

    def __await__(self):
        got = yield self.tag
        return got


def drive(coro):
    seen = []
    value = None
    try:
        while True:
            tag = coro.send(value)
            seen.append(tag)
            value = ("sent", tag)
    except StopIteration as stop:
        return seen, stop.value


def run(coro):
    seen, value = drive(coro)
    assert seen == [], seen
    return value


async def collect(*items):
    return items


async def head_and_rest(a, *rest):
    return a, rest


async def with_default(a, b=5, *rest):
    return a, b, rest


async def pausing(tag, *rest):
    got = await Suspend(tag)
    return got, len(rest)


async def failing(*parts):
    raise KeyError(parts)


class Manager:
    def __init__(self, suppress=False):
        self.suppress = suppress
        self.exits = []

    async def __aenter__(self):
        return self

    async def __aexit__(self, *exc):
        self.exits.append(tuple(None if e is None else type(e).__name__ for e in exc[:2]))
        return self.suppress


class VarargsCoroutines(unittest.TestCase):
    def test_binding(self):
        async def main():
            return (
                await collect(),
                await collect(1),
                await collect(1, 2, 3),
                await head_and_rest(1),
                await head_and_rest(1, 2, 3),
                await with_default(1),
                await with_default(1, 2),
                await with_default(1, 2, 3, 4),
            )

        for _ in range(3):
            self.assertEqual(
                run(main()),
                ((), (1,), (1, 2, 3), (1, ()), (1, (2, 3)), (1, 5, ()), (1, 2, ()), (1, 2, (3, 4))),
            )

    def test_hot_loop(self):
        async def main(n):
            total = 0
            for i in range(n):
                a, rest = await head_and_rest(i, i + 1, i + 2)
                total += a + sum(rest) + len(await collect(i, i))
            return total

        expected = sum(3 * i + 3 + 2 for i in range(N))
        for _ in range(2):
            self.assertEqual(run(main(N)), expected)

    def test_the_tuple_is_a_fresh_tuple(self):
        async def main():
            first = await collect(1, 2)
            second = await collect(1, 2)
            return type(first) is tuple, first == second, [x for x in first]

        self.assertEqual(run(main()), (True, True, [1, 2]))

    def test_spread_arguments(self):
        async def main(n):
            args = (1, 2, 3)
            out = None
            for _ in range(n):
                out = (await collect(*args), await head_and_rest(*args), await collect(0, *args))
            return out

        self.assertEqual(run(main(500)), ((1, 2, 3), (1, (2, 3)), (0, 1, 2, 3)))

    def test_suspension_inside(self):
        async def main():
            out = []
            for i in range(5):
                out.append(await pausing(i, "x", "y"))
            return out

        seen, value = drive(main())
        self.assertEqual(seen, [0, 1, 2, 3, 4])
        self.assertEqual(value, [(("sent", i), 2) for i in range(5)])

    def test_errors_inside(self):
        async def main(n):
            caught = 0
            for i in range(n):
                try:
                    await failing(i, "p")
                except KeyError as exc:
                    caught += exc.args[0][0] == i
            return caught

        self.assertEqual(run(main(300)), 300)

    def test_wrong_arguments(self):
        async def main():
            await head_and_rest()

        with self.assertRaises(TypeError):
            run(main())

        async def keyword():
            return await head_and_rest(a=1)

        self.assertEqual(run(keyword()), (1, ()))

    def test_async_with_through_a_varargs_exit(self):
        async def main(n):
            m = Manager()
            for _ in range(n):
                async with m as got:
                    pass
            return got is m, len(m.exits), set(m.exits)

        self.assertEqual(run(main(N)), (True, N, {(None, None)}))

    def test_async_with_exception_and_suppression(self):
        async def main(suppress):
            m = Manager(suppress)
            reached = False
            try:
                async with m:
                    raise ValueError("inside")
                reached = True
            except ValueError:
                return m.exits, "raised", reached
            return m.exits, "suppressed", reached

        for _ in range(50):
            loud = run(main(False))
            quiet = run(main(True))
        self.assertEqual(loud, ([("type", "ValueError")], "raised", False))
        self.assertEqual(quiet, ([("type", "ValueError")], "suppressed", True))

    def test_methods_and_generators_with_varargs(self):
        class Box:
            async def put(self, *items):
                return (self, items)

        def gen(*items):
            yield from items

        async def agen(*items):
            for item in items:
                yield item

        async def main():
            b = Box()
            owner, items = await b.put(1, 2)
            return owner is b, items, list(gen(1, 2, 3)), [x async for x in agen(4, 5)]

        for _ in range(200):
            got = run(main())
        self.assertEqual(got, (True, (1, 2), [1, 2, 3], [4, 5]))


if __name__ == "__main__":
    unittest.main()
