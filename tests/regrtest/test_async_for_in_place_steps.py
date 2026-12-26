"""`async for` over an async generator resumes it in place.

The loop's step (`GET_ANEXT` with the `SEND` that awaits it at once) resumes
the generator without an `asend` awaitable or a `StopIteration` to carry the
item, in the interpreter and in compiled loops alike. These tests pin what
must not change: items and their order, suspensions on an inner `await`
passing through the consumer, exceptions and the generator's end, the
"already running" guard, the first-iteration hooks, tracing, and what a
frame sees while the generator runs.
"""

import asyncio
import sys
import types
import unittest


class Suspend:
    """An awaitable that suspends once with `tag` and returns what's sent."""

    def __init__(self, tag):
        self.tag = tag

    def __await__(self):
        got = yield self.tag
        return got


def drive(coro, sends=None):
    """Run `coro` to its end by hand: the values it suspended with and its
    result. Each resume sends the next of `sends` (or the tag doubled)."""
    seen = []
    value = None
    try:
        while True:
            tag = coro.send(value)
            seen.append(tag)
            value = sends.pop(0) if sends else (tag, tag)
    except StopIteration as stop:
        return seen, stop.value


def run(coro):
    seen, result = drive(coro)
    assert seen == [], seen
    return result


async def count(n):
    for i in range(n):
        yield i


async def count_awaiting(n):
    for i in range(n):
        got = await Suspend(i)
        yield (i, got)


async def doubled(source):
    async for v in source:
        yield v * 2


class Tracked:
    log = []

    def __init__(self, i):
        self.i = i

    def __del__(self):
        Tracked.log.append(self.i)


class AsyncForItems(unittest.TestCase):
    def test_items_in_order(self):
        async def main():
            out = []
            async for v in count(7):
                out.append(v)
            return out

        self.assertEqual(run(main()), list(range(7)))

    def test_empty_generator_and_else(self):
        async def main():
            out = []
            async for v in count(0):
                out.append(v)
            else:
                out.append("else")
            return out

        self.assertEqual(run(main()), ["else"])

    def test_break_skips_else_and_leaves_the_generator_resumable(self):
        async def main():
            g = count(10)
            out = []
            async for v in g:
                if v == 3:
                    break
                out.append(v)
            else:
                out.append("else")
            async for v in g:
                out.append(v)
            return out

        self.assertEqual(run(main()), [0, 1, 2, 4, 5, 6, 7, 8, 9])

    def test_hot_loop_with_work_in_the_body(self):
        async def main(n):
            total = 0
            odd = []
            async for v in count(n):
                total += v * 2
                if v & 1:
                    odd.append(v)
            return total, len(odd), odd[-1]

        for _ in range(3):
            self.assertEqual(run(main(4000)), (4000 * 3999, 2000, 3999))

    def test_many_short_loops(self):
        async def main(n):
            total = 0
            for i in range(n):
                async for v in count(5):
                    total += v + i
            return total

        self.assertEqual(run(main(3000)), sum(10 + 5 * i for i in range(3000)))

    def test_generator_wrapping_a_generator(self):
        async def main(n):
            total = 0
            async for v in doubled(doubled(count(n))):
                total += v
            return total

        for _ in range(3):
            self.assertEqual(run(main(3000)), 4 * sum(range(3000)))

    def test_items_with_finalizers_die_on_time(self):
        async def items(n):
            for i in range(n):
                yield Tracked(i)

        async def main(n):
            seen = 0
            async for t in items(n):
                seen += t.i
                t = None
            return seen

        Tracked.log = []
        self.assertEqual(run(main(3000)), sum(range(3000)))
        self.assertEqual(Tracked.log, list(range(3000)))

    def test_comprehensions(self):
        async def main():
            a = [v async for v in count(6)]
            b = [v async for v in count(6) if v & 1]
            c = {v: v * v async for v in count(4)}
            d = {v % 3 async for v in count(9)}
            e = [(x, y) async for x in count(2) async for y in count(2)]
            return a, b, c, d, e

        self.assertEqual(
            run(main()),
            (
                [0, 1, 2, 3, 4, 5],
                [1, 3, 5],
                {0: 0, 1: 1, 2: 4, 3: 9},
                {0, 1, 2},
                [(0, 0), (0, 1), (1, 0), (1, 1)],
            ),
        )

    def test_hot_comprehension(self):
        async def main(n):
            total = 0
            for _ in range(n):
                total += sum([v async for v in count(6) if v != 2])
            return total

        self.assertEqual(run(main(2500)), 2500 * 13)

    def test_async_generator_expression(self):
        async def main():
            gen = (v + 1 async for v in count(4))
            return [v async for v in gen]

        self.assertEqual(run(main()), [1, 2, 3, 4])


class AsyncForSuspensions(unittest.TestCase):
    def test_inner_await_passes_through_the_consumer(self):
        async def main():
            out = []
            async for item in count_awaiting(3):
                out.append(item)
            return out

        seen, result = drive(main())
        self.assertEqual(seen, [0, 1, 2])
        self.assertEqual(result, [(0, (0, 0)), (1, (1, 1)), (2, (2, 2))])

    def test_sent_values_reach_the_inner_await(self):
        async def main():
            return [item async for item in count_awaiting(3)]

        seen, result = drive(main(), sends=["a", "b", "c"])
        self.assertEqual(seen, [0, 1, 2])
        self.assertEqual(result, [(0, "a"), (1, "b"), (2, "c")])

    def test_several_suspensions_per_item(self):
        async def gen(n):
            for i in range(n):
                a = await Suspend(("a", i))
                b = await Suspend(("b", i))
                yield a[0], b[0]

        async def main(n):
            out = []
            async for item in gen(n):
                out.append(item)
            return out

        seen, result = drive(main(3))
        self.assertEqual(seen, [(k, i) for i in range(3) for k in "ab"])
        self.assertEqual(result, [(("a", i), ("b", i)) for i in range(3)])

    def test_hot_loop_that_suspends_now_and_then(self):
        async def gen(n):
            for i in range(n):
                if i % 500 == 0:
                    await Suspend(i)
                yield i

        async def main(n):
            total = 0
            async for v in gen(n):
                total += v
            return total

        seen, result = drive(main(3000))
        self.assertEqual(seen, [0, 500, 1000, 1500, 2000, 2500])
        self.assertEqual(result, sum(range(3000)))

    def test_throw_while_suspended_reaches_the_generator(self):
        log = []

        async def gen():
            try:
                await Suspend("inner")
                yield 1
            except KeyError as exc:
                log.append(("caught", exc.args))
                yield "recovered"
            finally:
                log.append("finally")

        async def main():
            out = []
            async for v in gen():
                out.append(v)
            return out

        coro = main()
        self.assertEqual(coro.send(None), "inner")
        with self.assertRaises(StopIteration) as stop:
            coro.throw(KeyError("k"))
        self.assertEqual(stop.exception.value, ["recovered"])
        self.assertEqual(log, [("caught", ("k",)), "finally"])

    def test_close_while_suspended_runs_the_generators_finally(self):
        log = []

        async def gen():
            try:
                await Suspend("inner")
                yield 1
            finally:
                log.append("finally")

        async def main():
            async for v in gen():
                log.append(v)

        coro = main()
        self.assertEqual(coro.send(None), "inner")
        coro.close()
        self.assertEqual(log, ["finally"])

    def test_asyncio_sleep_inside_the_generator(self):
        async def gen(n):
            for i in range(n):
                await asyncio.sleep(0)
                yield i

        async def main():
            other = []

            async def side():
                for i in range(5):
                    other.append(i)
                    await asyncio.sleep(0)

            task = asyncio.ensure_future(side())
            got = [v async for v in gen(5)]
            await task
            return got, other

        self.assertEqual(asyncio.run(main()), ([0, 1, 2, 3, 4], [0, 1, 2, 3, 4]))

    def test_cancellation_mid_iteration(self):
        log = []

        async def gen():
            try:
                i = 0
                while True:
                    await asyncio.sleep(0)
                    yield i
                    i += 1
            finally:
                log.append("gen closed")

        async def consume():
            try:
                async for v in gen():
                    log.append(v)
            except asyncio.CancelledError:
                log.append("cancelled")
                raise

        async def main():
            task = asyncio.ensure_future(consume())
            for _ in range(6):
                await asyncio.sleep(0)
            task.cancel()
            try:
                await task
            except asyncio.CancelledError:
                pass
            return task.cancelled()

        self.assertTrue(asyncio.run(main()))
        self.assertEqual(log[:2], [0, 1])
        self.assertEqual(log[-2:], ["gen closed", "cancelled"])


class AsyncForEndsAndErrors(unittest.TestCase):
    def test_exception_from_the_body_propagates(self):
        async def gen():
            yield 1
            raise ValueError("boom")

        async def main():
            out = []
            try:
                async for v in gen():
                    out.append(v)
            except ValueError as exc:
                out.append(str(exc))
            return out

        self.assertEqual(run(main()), [1, "boom"])

    def test_traceback_names_both_frames(self):
        async def gen():
            yield 1
            raise ValueError("boom")

        async def main():
            async for v in gen():
                pass

        try:
            run(main())
        except ValueError as exc:
            tb = exc.__traceback__
        else:
            self.fail("no ValueError")
        names = []
        while tb is not None:
            names.append(tb.tb_frame.f_code.co_name)
            tb = tb.tb_next
        self.assertEqual(names[-2:], ["main", "gen"])

    def test_stop_iteration_in_the_body_is_a_runtime_error(self):
        async def gen():
            yield 1
            raise StopIteration

        async def main():
            async for v in gen():
                pass

        with self.assertRaises(RuntimeError) as caught:
            run(main())
        self.assertIsInstance(caught.exception.__cause__, StopIteration)

    def test_stop_async_iteration_in_the_body_is_a_runtime_error(self):
        async def gen():
            yield 1
            raise StopAsyncIteration

        async def main():
            async for v in gen():
                pass

        with self.assertRaises(RuntimeError):
            run(main())

    def test_exhausted_generator_ends_the_next_loop_at_once(self):
        async def main():
            g = count(2)
            first = [v async for v in g]
            second = [v async for v in g]
            return first, second

        self.assertEqual(run(main()), ([0, 1], []))

    def test_loop_in_try_finally(self):
        log = []

        async def main():
            try:
                async for v in count(3):
                    log.append(v)
            finally:
                log.append("done")
            return "ok"

        self.assertEqual(run(main()), "ok")
        self.assertEqual(log, [0, 1, 2, "done"])

    def test_generator_already_running(self):
        async def gen():
            await Suspend("inner")
            yield 1

        async def consume(g):
            async for v in g:
                pass

        g = gen()
        first = consume(g)
        self.assertEqual(first.send(None), "inner")
        second = consume(g)
        with self.assertRaises(RuntimeError) as caught:
            second.send(None)
        self.assertIn("already running", str(caught.exception))
        first.close()
        run(g.aclose())

    def test_iterating_itself_from_its_own_body(self):
        async def gen():
            me = holder[0]
            try:
                async for v in me:
                    pass
            except (RuntimeError, ValueError) as exc:
                yield type(exc).__name__
            else:
                yield "no error"

        async def main():
            g = gen()
            holder.append(g)
            return [v async for v in g]

        holder = []
        (name,) = run(main())
        self.assertIn(name, ("RuntimeError", "ValueError"))

    def test_generator_exit_in_a_hot_loop_keeps_items_exact(self):
        async def gen(n):
            for i in range(n):
                if i == n - 1:
                    raise KeyError(i)
                yield i

        async def main(n):
            total = 0
            try:
                async for v in gen(n):
                    total += v
            except KeyError as exc:
                return total, exc.args[0]

        self.assertEqual(run(main(3000)), (sum(range(2999)), 2999))


class AsyncForHooksAndFrames(unittest.TestCase):
    def test_firstiter_hook_runs_once_per_generator(self):
        calls = []
        old = sys.get_asyncgen_hooks()
        sys.set_asyncgen_hooks(firstiter=calls.append)
        try:

            async def main():
                g = count(3)
                async for v in g:
                    pass
                async for v in g:
                    pass
                return g

            g = run(main())
        finally:
            sys.set_asyncgen_hooks(*old)
        self.assertEqual(len(calls), 1)
        self.assertIs(calls[0], g)

    def test_firstiter_hook_error_propagates(self):
        def hook(agen):
            raise LookupError("no hook")

        old = sys.get_asyncgen_hooks()
        sys.set_asyncgen_hooks(firstiter=hook)
        try:

            async def main():
                async for v in count(3):
                    pass

            with self.assertRaises(LookupError):
                run(main())
        finally:
            sys.set_asyncgen_hooks(*old)

    def test_generator_body_sees_its_consumer(self):
        async def gen(n):
            for i in range(n):
                caller = sys._getframe(1)
                yield caller.f_code.co_name, caller.f_lineno

        async def main(n):
            seen = set()
            async for item in gen(n):  # the line the generator reports
                seen.add(item)
            return seen

        line = main.__code__.co_firstlineno + 2
        for _ in range(3):
            self.assertEqual(run(main(3000)), {("main", line)})

    def test_ag_running_and_frame_while_resumed(self):
        async def gen():
            g = holder[0]
            yield g.ag_running, g.ag_frame is not None

        async def main():
            g = gen()
            holder.append(g)
            return [v async for v in g]

        holder = []
        self.assertEqual(run(main()), [(True, True)])

    def test_tracing_sees_the_same_lines_and_results(self):
        async def main():
            out = []
            async for v in count(3):
                out.append(v)
            return out

        events = []

        def tracer(frame, event, arg):
            if frame.f_code.co_name in ("main", "count"):
                events.append((frame.f_code.co_name, event))
            return tracer

        sys.settrace(tracer)
        try:
            traced = run(main())
        finally:
            sys.settrace(None)
        self.assertEqual(traced, [0, 1, 2])
        self.assertEqual(traced, run(main()))
        names = {name for name, _ in events}
        self.assertEqual(names, {"main", "count"})
        self.assertEqual(sum(1 for e in events if e == ("count", "call")), 4)

    def test_class_based_iterators_still_work(self):
        class Ticker:
            def __init__(self, n):
                self.i = 0
                self.n = n

            def __aiter__(self):
                return self

            async def __anext__(self):
                if self.i >= self.n:
                    raise StopAsyncIteration
                self.i += 1
                return self.i

        async def main(n):
            total = 0
            async for v in Ticker(n):
                total += v
            return total

        self.assertEqual(run(main(2500)), sum(range(1, 2501)))

    def test_anext_and_asend_awaitables_unchanged(self):
        async def echo():
            got = yield "first"
            while True:
                got = yield got

        async def main():
            g = echo()
            a = await anext(g)
            b = await g.asend("x")
            c = await g.__anext__()
            await g.aclose()
            return a, b, c

        self.assertEqual(run(main()), ("first", "x", None))

    def test_types_coroutine_consumer(self):
        @types.coroutine
        def pause(tag):
            got = yield tag
            return got

        async def gen():
            for i in range(3):
                got = await pause(i)
                yield got

        async def main():
            return [v async for v in gen()]

        seen, result = drive(main(), sends=["x", "y", "z"])
        self.assertEqual(seen, [0, 1, 2])
        self.assertEqual(result, ["x", "y", "z"])


if __name__ == "__main__":
    unittest.main()
