"""Deque for loops, awaited coroutine bodies with loops, and native-init
constructors called with keywords, each in a loop hot enough to compile."""

import asyncio
import collections
import unittest

N = 3000


class OwnIter(collections.deque):
    def __iter__(self):
        return iter(["own"])


class SubDeque(collections.deque):
    pass


class DequeLoopTests(unittest.TestCase):
    def test_loops(self):
        def walk(d):
            out = []
            for x in d:
                out.append(x)
            return out

        results = set()
        for i in range(N):
            results.add(tuple(walk(collections.deque())))
            results.add(tuple(walk(collections.deque([1, 2]))))
            results.add(tuple(walk(SubDeque([3]))))
            results.add(tuple(walk(OwnIter([4, 5]))))
        self.assertEqual(results, {(), (1, 2), (3,), ("own",)})

    def test_mutation_during_loop(self):
        def mutate(d):
            seen = []
            for x in d:
                seen.append(x)
                d.append(x)
            return seen

        for i in range(N // 10):
            d = collections.deque([1, 2, 3])
            with self.assertRaises(RuntimeError):
                mutate(d)
            self.assertEqual(list(d), [1, 2, 3, 1])

    def test_generator_over_mutated_deque(self):
        for i in range(N // 10):
            d = collections.deque([1])
            g = (x for x in d)
            d.append(2)
            with self.assertRaises(RuntimeError):
                list(g)

    def test_event_cycles(self):
        async def cycle(n):
            e = asyncio.Event()
            count = 0
            for _ in range(n):
                e.set()
                await e.wait()
                e.clear()
                count += 1
            return count, e.is_set()

        self.assertEqual(asyncio.run(cycle(N)), (N, False))


class Handle:
    def __init__(self):
        self.calls = 0

    def cancel(self):
        self.calls += 1


class LoopyExit:
    """An `__aexit__` with a loop that only runs for an exception group."""

    def __init__(self):
        self.h = Handle()
        self.seen = []

    async def __aenter__(self):
        return self

    async def __aexit__(self, et, ev, tb):
        if self.h is not None:
            self.h.cancel()
        if et is not None:
            for e in getattr(ev, "exceptions", ()):
                self.seen.append(type(e).__name__)
            return et is ValueError
        return None


async def inside(cm, i):
    async with cm:
        if i == -1:
            raise ValueError("x")
        if i == -2:
            raise ExceptionGroup("g", [KeyError("k"), TypeError("t")])
        return i * 2


class AwaitedBodyTests(unittest.TestCase):
    def test_return_inside_async_with(self):
        async def main():
            cm = LoopyExit()
            total = 0
            for i in range(N):
                total += await inside(cm, i)
            return total, cm.h.calls

        self.assertEqual(asyncio.run(main()), (N * (N - 1), N))

    def test_exceptions_through_loopy_exit(self):
        async def main():
            cm = LoopyExit()
            for i in range(N):
                await inside(cm, i)
            r = await inside(cm, -1)
            try:
                await inside(cm, -2)
            except ExceptionGroup as eg:
                caught = len(eg.exceptions)
            return r, caught, cm.seen, cm.h.calls

        self.assertEqual(
            asyncio.run(main()), (None, 2, ["KeyError", "TypeError"], N + 2)
        )

    def test_timeouts(self):
        async def quick():
            return 7

        async def main():
            total = 0
            for _ in range(N // 10):
                total += await asyncio.wait_for(quick(), 1)
                async with asyncio.timeout(1):
                    total += 1
            try:
                await asyncio.wait_for(asyncio.sleep(1), 0.001)
            except TimeoutError:
                total += 1000
            return total

        self.assertEqual(asyncio.run(main()), (N // 10) * 8 + 1000)

    def test_get_running_loop(self):
        async def main():
            loop = asyncio.get_running_loop()
            same = 0
            for _ in range(N):
                if asyncio.get_running_loop() is loop:
                    same += 1
                if asyncio.events._get_running_loop() is loop:
                    same += 1
            return same

        self.assertEqual(asyncio.run(main()), 2 * N)
        with self.assertRaisesRegex(RuntimeError, "no running event loop"):
            asyncio.get_running_loop()
        self.assertIsNone(asyncio.events._get_running_loop())


class FutureSub(asyncio.Future):
    pass


class NativeInitConstructorTests(unittest.TestCase):
    def test_future_and_task_keywords(self):
        async def coro(i):
            return i

        async def main():
            loop = asyncio.get_running_loop()
            total = 0
            for i in range(N):
                f = asyncio.Future(loop=loop)
                g = FutureSub(loop=loop)
                self.assertIs(f.get_loop(), loop)
                self.assertIs(type(g), FutureSub)
                f.set_result(i)
                total += f.result()
                t = asyncio.Task(coro(1), loop=loop, name="t")
                total += await t
            t = asyncio.Task(coro=coro(5), loop=loop, name="kw")
            self.assertEqual(t.get_name(), "kw")
            total += await t
            return total

        self.assertEqual(asyncio.run(main()), N * (N - 1) // 2 + N + 5)

    def test_future_argument_errors(self):
        async def main():
            loop = asyncio.get_running_loop()
            shapes = [
                ((1,), {}, "Future() takes no positional arguments"),
                ((1, 2), {}, r"Future\(\) takes at most 1 argument \(2 given\)"),
                ((), {"bogus": 1}, "Future() got an unexpected keyword argument 'bogus'"),
                (
                    (),
                    {"loop": loop, "bogus": 1},
                    r"Future\(\) takes at most 1 keyword argument \(2 given\)",
                ),
                ((1,), {"loop": loop}, r"Future\(\) takes at most 1 argument \(2 given\)"),
            ]
            for _ in range(N // 100):
                for args, kwargs, msg in shapes:
                    with self.assertRaises(TypeError) as cm:
                        asyncio.Future(*args, **kwargs)
                    if "\\" in msg:
                        self.assertRegex(str(cm.exception), msg)
                    else:
                        self.assertEqual(str(cm.exception), msg)

        asyncio.run(main())

    def test_task_argument_errors(self):
        async def coro():
            return 1

        async def main():
            loop = asyncio.get_running_loop()
            made = []

            def c():
                made.append(coro())
                return made[-1]

            shapes = [
                (lambda: asyncio.Task(), "Task() missing required argument 'coro' (pos 1)"),
                (
                    lambda: asyncio.Task(c(), bogus=1),
                    "Task() got an unexpected keyword argument 'bogus'",
                ),
                (
                    lambda: asyncio.Task(c(), 1),
                    "Task() takes exactly 1 positional argument (2 given)",
                ),
                (
                    lambda: asyncio.Task(name="x"),
                    "Task() missing required argument 'coro' (pos 1)",
                ),
                (
                    lambda: asyncio.Task(c(), coro=1),
                    "argument for Task() given by name ('coro') and position (1)",
                ),
                (
                    lambda: asyncio.Task(c(), 1, 2, 3, 4, 5),
                    "Task() takes at most 5 arguments (6 given)",
                ),
            ]
            for _ in range(N // 100):
                for make, msg in shapes:
                    with self.assertRaises(TypeError) as cm:
                        make()
                    self.assertEqual(str(cm.exception), msg)
            for x in made:
                x.close()

        asyncio.run(main())


if __name__ == "__main__":
    unittest.main()
