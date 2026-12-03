"""An async generator's `asend`, `aclose` and `__anext__` awaitables are
made and driven in compiled code.

`await g.asend(v)`, `await g.aclose()` and `await g.__anext__()` no longer
leave compiled code for the method call or the `await`. These tests pin
what the awaitables do: the values they complete with, the errors they
raise, the warning an awaitable dropped undriven is owed, when the
first-iteration hook runs, and that the methods read as ordinary bound
methods.
"""

import gc
import sys
import unittest
import warnings

N = 2500


def run(coro):
    try:
        coro.send(None)
    except StopIteration as stop:
        return stop.value
    raise AssertionError("coroutine suspended")


async def echo():
    got = yield "first"
    while True:
        got = yield got


async def count(n):
    for i in range(n):
        yield i


class Awaitables(unittest.TestCase):
    def test_asend_round_trips(self):
        async def main():
            g = echo()
            out = [await g.asend(None)]
            for v in ("a", "b", 3):
                out.append(await g.asend(v))
            await g.aclose()
            return out

        self.assertEqual(run(main()), ["first", "a", "b", 3])

    def test_hot_asend_and_anext(self):
        async def main(n):
            g = echo()
            await g.__anext__()
            total = 0
            for i in range(n):
                total += await g.asend(i)
                await g.__anext__()
            await g.aclose()
            return total

        for _ in range(2):
            self.assertEqual(run(main(N)), sum(range(N)))

    def test_many_short_generators(self):
        async def main(n):
            total = 0
            for i in range(n):
                g = count(3)
                total += await g.asend(None)
                total += await g.__anext__()
                total += await anext(g)
                await g.aclose()
            return total

        self.assertEqual(run(main(N)), 3 * N)

    def test_end_raises_stop_async_iteration(self):
        async def main():
            g = count(1)
            first = await g.asend(None)
            try:
                await g.asend(None)
            except StopAsyncIteration:
                ended = True
            else:
                ended = False
            try:
                await g.__anext__()
            except StopAsyncIteration:
                again = True
            else:
                again = False
            return first, ended, again

        self.assertEqual(run(main()), (0, True, True))

    def test_non_none_send_to_a_new_generator(self):
        async def main():
            g = echo()
            try:
                await g.asend(5)
            except TypeError as exc:
                return "just-started" in str(exc)

        self.assertTrue(run(main()))

    def test_aclose_states(self):
        log = []

        async def guarded():
            try:
                yield 1
                yield 2
            finally:
                log.append("closed")

        async def main():
            fresh = guarded()
            await fresh.aclose()
            started = guarded()
            await started.asend(None)
            await started.aclose()
            await started.aclose()
            done = guarded()
            async for _ in done:
                pass
            await done.aclose()
            return len(log)

        self.assertEqual(run(main()), 2)

    def test_aclose_refused(self):
        async def stubborn():
            try:
                yield 1
            except GeneratorExit:
                yield 2

        async def main():
            g = stubborn()
            await g.asend(None)
            try:
                await g.aclose()
            except RuntimeError as exc:
                return "ignored GeneratorExit" in str(exc)

        self.assertTrue(run(main()))

    def test_athrow(self):
        async def catcher():
            while True:
                try:
                    yield "ready"
                except KeyError as exc:
                    yield ("caught", exc.args[0])

        async def main():
            g = catcher()
            await g.asend(None)
            got = await g.athrow(KeyError("k"))
            try:
                await g.athrow(ValueError("out"))
            except ValueError as exc:
                return got, str(exc)

        self.assertEqual(run(main()), (("caught", "k"), "out"))

    def test_awaitable_cannot_be_reused(self):
        async def main():
            g = echo()
            aw = g.asend(None)
            first = await aw
            try:
                await aw
            except RuntimeError as exc:
                return first, "reuse" in str(exc)

        self.assertEqual(run(main()), ("first", True))

    def test_bound_methods_read_normally(self):
        async def main():
            g = echo()
            send = g.asend
            first = await send(None)
            second = await send("x")
            names = (g.asend.__name__, g.aclose.__name__, g.__anext__.__name__)
            owner = g.asend.__self__ is g
            await g.aclose()
            return first, second, names, owner

        self.assertEqual(
            run(main()), ("first", "x", ("asend", "aclose", "__anext__"), True)
        )

    def test_generator_methods_absent_on_async_generators(self):
        g = echo()
        for name in ("send", "throw", "close", "__next__"):
            self.assertFalse(hasattr(g, name), name)
        run(g.aclose())


class Dropped(unittest.TestCase):
    def test_undriven_awaitable_warns(self):
        async def main(n):
            g = echo()
            await g.asend(None)
            for _ in range(n):
                g.asend(1)
            await g.aclose()

        with warnings.catch_warnings(record=True) as caught:
            warnings.simplefilter("always")
            run(main(40))
            gc.collect()
        messages = [str(w.message) for w in caught if issubclass(w.category, RuntimeWarning)]
        self.assertEqual(len(messages), 40)
        self.assertTrue(all("asend" in m and "never awaited" in m for m in messages))

    def test_driven_awaitables_do_not_warn(self):
        async def main(n):
            g = echo()
            await g.asend(None)
            for i in range(n):
                await g.asend(i)
                await g.__anext__()
            await g.aclose()

        with warnings.catch_warnings(record=True) as caught:
            warnings.simplefilter("always")
            run(main(N))
            gc.collect()
        self.assertEqual([str(w.message) for w in caught], [])


class Hooks(unittest.TestCase):
    def test_first_iteration_hook_runs_at_the_first_method_call(self):
        calls = []
        old = sys.get_asyncgen_hooks()
        sys.set_asyncgen_hooks(firstiter=calls.append)
        try:

            async def main():
                seen = []
                for _ in range(200):
                    g = count(2)
                    before = len(calls)
                    aw = g.asend(None)
                    seen.append(len(calls) - before)
                    await aw
                    await g.asend(None)
                    await g.aclose()
                return seen

            seen = run(main())
        finally:
            sys.set_asyncgen_hooks(*old)
        self.assertEqual(seen, [1] * 200)
        self.assertEqual(len(calls), 200)

    def test_tracing_gives_the_same_results(self):
        async def main():
            g = echo()
            out = [await g.asend(None), await g.asend("t"), await g.__anext__()]
            await g.aclose()
            return out

        plain = run(main())
        sys.settrace(lambda frame, event, arg: None)
        try:
            traced = run(main())
        finally:
            sys.settrace(None)
        self.assertEqual(plain, traced)
        self.assertEqual(plain, ["first", "t", None])


if __name__ == "__main__":
    unittest.main()
