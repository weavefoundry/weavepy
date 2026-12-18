"""Coroutines awaited in place that suspend, at several depths."""

import asyncio
import gc
import inspect
import sys
import types
import unittest
import weakref


@types.coroutine
def give(x):
    return (yield x)


class Give:
    def __init__(self, x):
        self.x = x

    def __await__(self):
        return (yield self.x)


async def leaf(x):
    return await give(x)


async def mid(x):
    r = await leaf(x)
    return r + 1


async def top(x):
    r = await mid(x)
    return r * 2


def drive(coro, reply=lambda x: x):
    got = []
    send = None
    try:
        while True:
            x = coro.send(send)
            got.append(x)
            send = reply(x)
    except StopIteration as e:
        return got, e.value


class Values(unittest.TestCase):
    def test_depths(self):
        for i in range(400):
            self.assertEqual(drive(leaf(i)), ([i], i))
            self.assertEqual(drive(mid(i)), ([i], i + 1))
            self.assertEqual(drive(top(i)), ([i], (i + 1) * 2))

    def test_several_suspensions(self):
        async def inner(n):
            s = 0
            for i in range(n):
                s += await give(i)
            return s

        async def outer(n):
            a = await inner(n)
            b = await inner(n + 1)
            return a, b

        for _ in range(200):
            got, v = drive(outer(3), lambda x: x * 10)
            self.assertEqual(got, [0, 1, 2, 0, 1, 2, 3])
            self.assertEqual(v, (30, 60))

    def test_sometimes_suspends(self):
        async def maybe(i):
            if i % 3 == 0:
                return await give(i)
            return -i

        async def outer(i):
            return await maybe(i), await maybe(i + 1)

        for i in range(300):
            got, v = drive(outer(i))
            self.assertEqual(got, [j for j in (i, i + 1) if j % 3 == 0])
            self.assertEqual(v, tuple(j if j % 3 == 0 else -j
                                      for j in (i, i + 1)))

    def test_custom_awaitable(self):
        async def a(i):
            return await Give(i)

        async def b(i):
            return [await a(i), await Give(-i)]

        for i in range(300):
            self.assertEqual(drive(b(i)), ([i, -i], [i, -i]))

    def test_await_within_an_expression(self):
        async def f(i):
            xs = [i, i + 1]
            return (xs, "k", await leaf(i), {"a": await leaf(i + 1)},
                    i + await leaf(i + 2))

        for i in range(300):
            got, v = drive(f(i))
            self.assertEqual(got, [i, i + 1, i + 2])
            self.assertEqual(v, ([i, i + 1], "k", i, {"a": i + 1}, 2 * i + 2))

    def test_methods_and_arguments(self):
        class C:
            def __init__(self, v):
                self.v = v

            async def get(self, *args, k=1, **kw):
                await give((args, k, kw))
                return self.v

            async def go(self):
                return await self.get(1, 2, k=3, z=4) + await self.get()

        for i in range(300):
            got, v = drive(C(i).go())
            self.assertEqual(got, [((1, 2), 3, {"z": 4}), ((), 1, {})])
            self.assertEqual(v, 2 * i)

    def test_closures(self):
        def make(n):
            async def add(x):
                nonlocal n
                n += await give(x)
                return n

            async def twice(x):
                return await add(x), await add(x), n

            return twice

        for i in range(300):
            self.assertEqual(drive(make(i)(5)), ([5, 5], (i + 5, i + 10, i + 10)))

    def test_recursion(self):
        async def walk(n):
            if not n:
                return await give("end")
            await give(n)
            return n + await walk(n - 1)

        for _ in range(100):
            got, v = drive(walk(12), lambda x: 0)
            self.assertEqual(got, [*range(12, 0, -1), "end"])
            self.assertEqual(v, 78)


class Errors(unittest.TestCase):
    def test_raise_after_a_suspension(self):
        async def bad(i):
            await give(i)
            raise ValueError(i)

        async def outer(i):
            try:
                await bad(i)
            except ValueError as e:
                await give("caught")
                return e.args[0]

        for i in range(300):
            self.assertEqual(drive(outer(i)), ([i, "caught"], i))

    def test_traceback_names_every_frame(self):
        async def bad(i):
            await give(i)
            raise ValueError(i)

        async def through(i):
            return await bad(i)

        async def outer(i):
            return await through(i)

        for i in range(200):
            try:
                drive(outer(i))
            except ValueError as e:
                tb, names = e.__traceback__, []
                while tb:
                    names.append(tb.tb_frame.f_code.co_name)
                    tb = tb.tb_next
                self.assertEqual(names[-3:], ["outer", "through", "bad"])
            else:
                self.fail("no error")

    def test_throw_into_the_chain(self):
        log = []

        async def inner():
            try:
                return await give("i")
            except KeyError as e:
                log.append(e.args[0])
                return await give("again")
            finally:
                log.append("inner out")

        async def outer():
            try:
                return await inner()
            finally:
                log.append("outer out")

        for i in range(200):
            log.clear()
            c = outer()
            self.assertEqual(c.send(None), "i")
            self.assertEqual(c.throw(KeyError(i)), "again")
            with self.assertRaises(StopIteration) as e:
                c.send("r")
            self.assertEqual(e.exception.value, "r")
            self.assertEqual(log, [i, "inner out", "outer out"])

    def test_close_mid_chain(self):
        log = []

        async def inner():
            try:
                await give(1)
            except GeneratorExit:
                log.append("exit")
                raise
            finally:
                log.append("fin")

        async def outer():
            try:
                await inner()
            finally:
                log.append("outer")

        for _ in range(200):
            log.clear()
            c = outer()
            c.send(None)
            c.close()
            self.assertEqual(log, ["exit", "fin", "outer"])
            self.assertIsNone(c.cr_frame)

    def test_dropped_mid_chain(self):
        log = []

        async def inner():
            try:
                await give(1)
            finally:
                log.append("fin")

        async def outer():
            await inner()

        for i in range(200):
            c = outer()
            c.send(None)
            del c
            if sys.implementation.name == "cpython" or len(log) <= i:
                gc.collect()
            self.assertEqual(len(log), i + 1)

    def test_suspended_inside_an_except_handler(self):
        async def inner(i):
            try:
                raise KeyError(i)
            except KeyError:
                r = await give(i)
                return r, sys.exc_info()[1].args[0]

        async def outer(i):
            try:
                raise ValueError(-i)
            except ValueError:
                r = await inner(i)
                return r, sys.exc_info()[1].args[0]

        for i in range(300):
            c = outer(i)
            self.assertEqual(c.send(None), i)
            self.assertIsNone(sys.exc_info()[1])
            try:
                raise OSError(9)
            except OSError as here:
                with self.assertRaises(StopIteration) as e:
                    c.send("v")
                self.assertIs(sys.exc_info()[1], here)
            self.assertEqual(e.exception.value, (("v", i), -i))

    def test_context_of_errors(self):
        async def inner():
            await give(1)
            raise TypeError("t")

        async def outer():
            try:
                raise ValueError("v")
            except ValueError:
                await inner()

        for _ in range(200):
            try:
                drive(outer())
            except TypeError as e:
                self.assertIsInstance(e.__context__, ValueError)

    def test_await_twice(self):
        async def inner():
            return await give(1)

        async def outer():
            c = inner()
            await c
            try:
                await c
            except RuntimeError as e:
                return str(e)

        for _ in range(100):
            self.assertEqual(
                drive(outer())[1], "cannot reuse already awaited coroutine")


class Introspection(unittest.TestCase):
    def test_cr_await_between_steps(self):
        for i in range(200):
            c = top(i)
            self.assertEqual(inspect.getcoroutinestate(c), "CORO_CREATED")
            c.send(None)
            self.assertEqual(inspect.getcoroutinestate(c), "CORO_SUSPENDED")
            m = c.cr_await
            self.assertEqual(m.cr_code.co_name, "mid")
            self.assertEqual(m.cr_frame.f_locals, {"x": i})
            lf = m.cr_await
            self.assertEqual(lf.cr_code.co_name, "leaf")
            self.assertFalse(lf.cr_running)
            self.assertEqual(lf.cr_await.gi_code.co_name, "give")
            self.assertIs(c.cr_await, m)
            self.assertEqual(
                lf.cr_frame.f_lineno, leaf.__code__.co_firstlineno + 1)
            with self.assertRaises(StopIteration) as e:
                c.send(5)
            self.assertEqual(e.exception.value, 12)
            self.assertIsNone(m.cr_frame)
            self.assertIsNone(lf.cr_await)

    def test_frames_while_running(self):
        seen = []

        async def inner():
            await give(1)
            f = sys._getframe()
            seen.append([f.f_code.co_name, f.f_back.f_code.co_name,
                         f.f_back.f_back.f_code.co_name])
            return 1

        async def outer():
            return await inner()

        for _ in range(150):
            drive(outer())
        self.assertEqual(seen, [["inner", "outer", "drive"]] * 150)

    def test_names(self):
        c = top(1)
        c.send(None)
        m = c.cr_await
        self.assertEqual((m.__name__, m.__qualname__), ("mid", "mid"))
        self.assertIsNone(m.cr_origin)
        c.close()

    def test_weak_reference_to_the_awaited(self):
        for _ in range(50):
            c = top(1)
            c.send(None)
            r = weakref.ref(c.cr_await)
            self.assertIsNotNone(r())
            c.close()
            del c
            gc.collect()
            self.assertIsNone(r())

    def test_traced(self):
        def run(i):
            events = []

            def tracer(frame, event, arg):
                name = frame.f_code.co_name
                if name in ("leaf", "mid", "top"):
                    if event in ("call", "return"):
                        events.append((name, event))
                    return tracer
                return None

            old = sys.gettrace()
            sys.settrace(tracer)
            try:
                drive(top(i))
            finally:
                sys.settrace(old)
            return events

        want = ([(n, "call") for n in ("top", "mid", "leaf")]
                + [(n, "return") for n in ("leaf", "mid", "top")]) * 2
        for i in range(100):
            drive(top(i))
        for i in range(3):
            self.assertEqual(run(i), want)

    def test_no_unawaited_warning(self):
        import warnings
        with warnings.catch_warnings():
            warnings.simplefilter("error")
            for i in range(200):
                c = top(i)
                c.send(None)
                c.close()


class Finalizers(unittest.TestCase):
    def test_locals_released_in_order(self):
        log = []

        class D:
            def __init__(self, n):
                self.n = n

            def __del__(self):
                log.append(self.n)

        async def inner(i):
            d = D("inner")
            await give(i)
            del d
            log.append("after")

        async def outer(i):
            d = D("outer")
            await inner(i)
            log.append("back")
            return d.n

        for i in range(200):
            log.clear()
            drive(outer(i))
            self.assertEqual(log, ["inner", "after", "back", "outer"])

    def test_yielded_value_lives_once(self):
        class Box:
            pass

        async def inner(b):
            return await give(b)

        async def outer():
            b = Box()
            r = weakref.ref(b)
            await inner(b)
            del b
            return r

        for _ in range(200):
            c = outer()
            b = c.send(None)
            del b
            with self.assertRaises(StopIteration) as e:
                c.send(None)
            r = e.exception.value
            del e, c
            self.assertIsNone(r())


class AsyncIteration(unittest.TestCase):
    def test_anext_that_suspends(self):
        class It:
            def __init__(self, n):
                self.n, self.i = n, 0

            def __aiter__(self):
                return self

            async def __anext__(self):
                self.i += 1
                if self.i > self.n:
                    raise StopAsyncIteration
                if self.i % 2:
                    await give(self.i)
                return self.i

        async def total(n):
            s = []
            async for x in It(n):
                s.append(x)
            return s

        for _ in range(150):
            got, v = drive(total(7))
            self.assertEqual(got, [1, 3, 5, 7])
            self.assertEqual(v, [1, 2, 3, 4, 5, 6, 7])

    def test_async_generator_that_awaits(self):
        async def agen(n):
            for i in range(n):
                yield await leaf(i)

        async def total(n):
            return [x async for x in agen(n)]

        for _ in range(150):
            self.assertEqual(drive(total(5)), ([0, 1, 2, 3, 4], [0, 1, 2, 3, 4]))

    def test_async_with_that_suspends(self):
        log = []

        class CM:
            async def __aenter__(self):
                await give("in")
                return self

            async def __aexit__(self, *exc):
                await give("out")
                log.append(exc[0])
                return True

        async def f(i):
            async with CM():
                if i % 2:
                    raise KeyError(i)
                await give("body")
            return i

        for i in range(200):
            log.clear()
            got, v = drive(f(i))
            self.assertEqual(v, i)
            if i % 2:
                self.assertEqual((got, log), (["in", "out"], [KeyError]))
            else:
                self.assertEqual((got, log), (["in", "body", "out"], [None]))


class Tasks(unittest.TestCase):
    def test_cancel_in_a_deep_chain(self):
        async def inner(log):
            try:
                await asyncio.sleep(100)
            except asyncio.CancelledError:
                log.append("inner")
                await asyncio.sleep(0)
                raise

        async def through(log):
            await inner(log)

        async def outer(log):
            try:
                await through(log)
            finally:
                log.append("outer")

        async def main():
            for i in range(60):
                log = []
                t = asyncio.create_task(outer(log))
                for _ in range(i % 3):
                    await asyncio.sleep(0)
                t.cancel(str(i))
                try:
                    await t
                except asyncio.CancelledError as e:
                    self.assertEqual(e.args, (str(i),))
                self.assertEqual(log, ["inner", "outer"] if i % 3 else [])
                self.assertTrue(t.cancelled())

        asyncio.run(main())

    def test_stack_of_a_waiting_task(self):
        async def inner(f):
            await f

        async def outer(f):
            await inner(f)

        async def main():
            loop = asyncio.get_running_loop()
            for _ in range(60):
                f = loop.create_future()
                t = loop.create_task(outer(f))
                await asyncio.sleep(0)
                self.assertEqual(
                    [x.f_code.co_name for x in t.get_stack()], ["outer"])
                self.assertIs(t._fut_waiter, f)
                f.set_result(None)
                await t

        asyncio.run(main())

    def test_gather_tree(self):
        async def node(d):
            if not d:
                await asyncio.sleep(0)
                return 1
            return sum(await asyncio.gather(node(d - 1), node(d - 1)))

        async def main():
            return [await node(5) for _ in range(6)]

        self.assertEqual(asyncio.run(main()), [32] * 6)

    def test_queue_of_chains(self):
        async def get(q):
            return await q.get()

        async def worker(q, out):
            while (x := await get(q)) is not None:
                out.append(x)

        async def main():
            q, out = asyncio.Queue(2), []
            ts = [asyncio.create_task(worker(q, out)) for _ in range(3)]
            for i in range(200):
                await q.put(i)
            for _ in ts:
                await q.put(None)
            await asyncio.gather(*ts)
            return out

        self.assertEqual(sorted(asyncio.run(main())), list(range(200)))


if __name__ == "__main__":
    unittest.main()
