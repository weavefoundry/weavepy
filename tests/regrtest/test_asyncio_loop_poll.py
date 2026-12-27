"""The event loop's poll, and what makes it leave the loop's own methods."""

import asyncio
import os
import signal
import socket
import sys
import threading
import time
import unittest
from unittest import mock


def run_on(loop, coro):
    try:
        return loop.run_until_complete(coro)
    finally:
        loop.close()


async def turns(n):
    for _ in range(n):
        await asyncio.sleep(0)
    return n


class StockLoop(unittest.TestCase):
    def test_many_turns(self):
        self.assertEqual(asyncio.run(turns(500)), 500)

    def test_call_order_across_turns(self):
        seen = []

        async def main():
            loop = asyncio.get_running_loop()
            done = loop.create_future()

            def step(i):
                seen.append(i)
                if i < 50:
                    loop.call_soon(step, i + 1)
                    loop.call_soon(seen.append, -i)
                else:
                    done.set_result(None)

            loop.call_soon(step, 0)
            await done

        asyncio.run(main())
        self.assertEqual([x for x in seen if x > 0], list(range(1, 51)))
        self.assertEqual([x for x in seen if x < 0],
                         [-i for i in range(1, 50)])

    def test_timers_fire_in_order(self):
        async def main():
            loop = asyncio.get_running_loop()
            seen = []
            done = loop.create_future()
            t0 = loop.time()
            loop.call_later(0.03, seen.append, "c")
            loop.call_later(0.01, seen.append, "a")
            loop.call_later(0.02, seen.append, "b")
            loop.call_later(0.04, done.set_result, None)
            await done
            return seen, loop.time() - t0

        seen, took = asyncio.run(main())
        self.assertEqual(seen, ["a", "b", "c"])
        self.assertGreaterEqual(took, 0.03)

    def test_cancelled_head_timer(self):
        async def main():
            loop = asyncio.get_running_loop()
            seen = []
            for _ in range(20):
                h = loop.call_later(0.001, seen.append, "no")
                h.cancel()
                await asyncio.sleep(0)
            done = loop.create_future()
            loop.call_later(0.005, done.set_result, 1)
            await done
            self.assertEqual(len(loop._scheduled), 0)
            return seen

        self.assertEqual(asyncio.run(main()), [])

    def test_many_cancelled_timers_are_dropped(self):
        async def main():
            loop = asyncio.get_running_loop()
            hs = [loop.call_later(1000 + i, print) for i in range(300)]
            for h in hs[:250]:
                h.cancel()
            await asyncio.sleep(0)
            await asyncio.sleep(0)
            left = len(loop._scheduled)
            for h in hs:
                h.cancel()
            return left

        self.assertEqual(asyncio.run(main()), 50)

    def test_sleep_between_turns(self):
        async def main():
            t0 = time.monotonic()
            for _ in range(5):
                await asyncio.sleep(0.004)
            return time.monotonic() - t0

        self.assertGreaterEqual(asyncio.run(main()), 0.015)

    def test_stop_while_idle(self):
        loop = asyncio.new_event_loop()
        try:
            for _ in range(10):
                loop.call_soon(loop.stop)
                loop.run_forever()
            loop.stop()
            loop.run_forever()
        finally:
            loop.close()

    def test_stop_from_thread_wakes_the_poll(self):
        loop = asyncio.new_event_loop()
        try:
            t = threading.Timer(
                0.02, lambda: loop.call_soon_threadsafe(loop.stop))
            t.start()
            t0 = time.monotonic()
            loop.call_later(30, print)
            loop.run_forever()
            self.assertLess(time.monotonic() - t0, 20)
            t.join()
        finally:
            loop.close()

    def test_run_once_of_a_closed_loop(self):
        loop = asyncio.new_event_loop()
        loop.close()
        with self.assertRaises(Exception):
            loop._run_once()


@unittest.skipIf(sys.platform == "win32", "the default loop there takes no descriptors")
class Descriptors(unittest.TestCase):
    def test_reader_and_writer(self):
        async def main():
            loop = asyncio.get_running_loop()
            a, b = socket.socketpair()
            a.setblocking(False)
            b.setblocking(False)
            got = []
            try:
                for i in range(50):
                    data = b"x%d" % i
                    await loop.sock_sendall(a, data)
                    got.append(await loop.sock_recv(b, 100) == data)
                ready = loop.create_future()

                def on_write():
                    loop.remove_writer(a)
                    ready.set_result("w")

                loop.add_writer(a, on_write)
                self.assertEqual(await ready, "w")
                both = loop.create_future()
                seen = set()

                def note(what):
                    seen.add(what)
                    if what == "r":
                        b.recv(10)
                        loop.remove_reader(b)
                    else:
                        loop.remove_writer(b)
                    if seen == {"r", "w"}:
                        both.set_result(None)

                a.send(b"1")
                loop.add_reader(b, note, "r")
                loop.add_writer(b, note, "w")
                await both
            finally:
                a.close()
                b.close()
            return all(got) and len(got) == 50

        self.assertTrue(asyncio.run(main()))

    def test_peer_hangs_up(self):
        async def main():
            loop = asyncio.get_running_loop()
            a, b = socket.socketpair()
            b.setblocking(False)
            loop.call_later(0.01, a.close)
            try:
                return await loop.sock_recv(b, 10)
            finally:
                b.close()

        self.assertEqual(asyncio.run(main()), b"")

    def test_streams_echo(self):
        async def main():
            async def serve(r, w):
                while line := await r.readline():
                    w.write(line.upper())
                    await w.drain()
                w.close()

            server = await asyncio.start_server(serve, "127.0.0.1", 0)
            port = server.sockets[0].getsockname()[1]
            r, w = await asyncio.open_connection("127.0.0.1", port)
            out = []
            for i in range(30):
                w.write(b"line %d\n" % i)
                out.append(await r.readline())
            w.close()
            await w.wait_closed()
            server.close()
            return out

        self.assertEqual(asyncio.run(main()),
                         [b"LINE %d\n" % i for i in range(30)])

    @unittest.skipUnless(hasattr(signal, "setitimer")
                         and hasattr(signal, "SIGALRM"), "needs setitimer")
    def test_signal_handler_runs_during_the_poll(self):
        hits = []
        old = signal.signal(signal.SIGALRM, lambda *a: hits.append(1))
        try:
            async def main():
                await turns(20)
                signal.setitimer(signal.ITIMER_REAL, 0.01)
                # (A loaded machine delivers the alarm late: the loop
                # keeps polling until the handler has run.)
                for _ in range(200):
                    if hits:
                        break
                    await asyncio.sleep(0.05)

            asyncio.run(main())
        finally:
            signal.setitimer(signal.ITIMER_REAL, 0)
            signal.signal(signal.SIGALRM, old)
        self.assertEqual(hits, [1])

    @unittest.skipUnless(hasattr(signal, "setitimer")
                         and hasattr(signal, "SIGALRM"), "needs setitimer")
    def test_signal_handler_raises_out_of_the_poll(self):
        class Stop(Exception):
            pass

        def handler(*a):
            raise Stop

        old = signal.signal(signal.SIGALRM, handler)
        loop = asyncio.new_event_loop()
        try:
            loop.run_until_complete(turns(20))
            loop.call_later(30, print)
            signal.setitimer(signal.ITIMER_REAL, 0.01)
            with self.assertRaises(Stop):
                loop.run_forever()
            signal.setitimer(signal.ITIMER_REAL, 0)
            self.assertEqual(loop.run_until_complete(turns(5)), 5)
        finally:
            signal.setitimer(signal.ITIMER_REAL, 0)
            signal.signal(signal.SIGALRM, old)
            loop.close()

    @unittest.skipUnless(hasattr(signal, "SIGUSR1")
                         and hasattr(os, "kill"), "needs SIGUSR1")
    def test_loop_signal_handler(self):
        async def main():
            loop = asyncio.get_running_loop()
            got = loop.create_future()
            loop.add_signal_handler(signal.SIGUSR1, got.set_result, "sig")
            loop.call_later(0.005, os.kill, os.getpid(), signal.SIGUSR1)
            try:
                return await asyncio.wait_for(got, 10)
            finally:
                loop.remove_signal_handler(signal.SIGUSR1)

        self.assertEqual(asyncio.run(main()), "sig")


@unittest.skipIf(sys.platform == "win32", "selector loops")
class Patched(unittest.TestCase):
    """An overridden part of a turn is called on every turn."""

    def test_subclass_time(self):
        class Loop(asyncio.SelectorEventLoop):
            calls = 0

            def time(self):
                Loop.calls += 1
                return super().time()

        run_on(Loop(), turns(50))
        self.assertGreaterEqual(Loop.calls, 50)

    def test_subclass_process_events(self):
        class Loop(asyncio.SelectorEventLoop):
            calls = 0

            def _process_events(self, events):
                Loop.calls += 1
                super()._process_events(events)

        run_on(Loop(), turns(50))
        self.assertGreaterEqual(Loop.calls, 50)

    def test_subclass_run_once(self):
        class Loop(asyncio.SelectorEventLoop):
            calls = 0

            def _run_once(self):
                Loop.calls += 1
                super()._run_once()

        run_on(Loop(), turns(50))
        self.assertGreaterEqual(Loop.calls, 50)

    def test_instance_time_set_between_turns(self):
        loop = asyncio.SelectorEventLoop()
        calls = []

        async def main():
            await turns(30)
            real = loop.time
            loop.time = lambda: (calls.append(1), real())[1]
            await turns(30)
            del loop.time
            n = len(calls)
            await turns(30)
            return n

        n = run_on(loop, main())
        self.assertGreaterEqual(n, 29)
        self.assertLessEqual(len(calls) - n, 1)

    def test_class_patched_between_turns(self):
        loop = asyncio.SelectorEventLoop()
        calls = []

        async def main():
            await turns(30)
            cls = asyncio.SelectorEventLoop
            real = cls._process_events

            def noted(self, events):
                calls.append(len(events))
                return real(self, events)

            with mock.patch.object(cls, "_process_events", noted):
                await turns(30)
            n = len(calls)
            await turns(30)
            return n

        n = run_on(loop, main())
        self.assertGreaterEqual(n, 29)
        self.assertLessEqual(len(calls) - n, 1)

    def test_selector_wrapped(self):
        import selectors

        class Counted(selectors.DefaultSelector):
            calls = 0

            def select(self, timeout=None):
                Counted.calls += 1
                return super().select(timeout)

        run_on(asyncio.SelectorEventLoop(Counted()), turns(50))
        self.assertGreaterEqual(Counted.calls, 50)

    def test_selector_select_patched_on_the_instance(self):
        loop = asyncio.SelectorEventLoop()
        calls = []

        async def main():
            await turns(30)
            sel = loop._selector
            real = sel.select
            sel.select = lambda t=None: (calls.append(t), real(t))[1]
            await turns(30)
            del sel.select
            n = len(calls)
            await turns(30)
            return n

        n = run_on(loop, main())
        self.assertGreaterEqual(n, 29)
        self.assertEqual(set(calls), {0})

    def test_selector_replaced(self):
        import selectors
        loop = asyncio.SelectorEventLoop()
        calls = []

        class Wrap:
            def __init__(self, inner):
                self.inner = inner

            def select(self, timeout=None):
                calls.append(timeout)
                return self.inner.select(timeout)

            def __getattr__(self, name):
                return getattr(self.inner, name)

        async def main():
            await turns(30)
            inner = loop._selector
            loop._selector = Wrap(inner)
            await turns(30)
            loop._selector = inner
            return len(calls)

        self.assertGreaterEqual(run_on(loop, main()), 29)

    def test_every_selector(self):
        import selectors
        for name in ("SelectSelector", "PollSelector", "EpollSelector",
                     "KqueueSelector", "DevpollSelector"):
            cls = getattr(selectors, name, None)
            if cls is None:
                continue
            with self.subTest(name):
                async def main():
                    loop = asyncio.get_running_loop()
                    a, b = socket.socketpair()
                    a.setblocking(False)
                    b.setblocking(False)
                    out = []
                    with a, b:
                        for i in range(20):
                            t = loop.create_task(loop.sock_recv(b, 10))
                            await asyncio.sleep(0)
                            await loop.sock_sendall(a, b"%d" % i)
                            out.append(await t)
                        await asyncio.sleep(0.003)
                    return out

                got = run_on(asyncio.SelectorEventLoop(cls()), main())
                self.assertEqual(got, [b"%d" % i for i in range(20)])

    def test_clock_patched(self):
        loop = asyncio.SelectorEventLoop()
        now = [time.monotonic()]

        async def main():
            await turns(20)
            with mock.patch("time.monotonic", lambda: now[0]):
                fut = loop.create_future()
                loop.call_later(50, fut.set_result, "late")
                now[0] += 100
                return await fut

        t0 = time.perf_counter()
        self.assertEqual(run_on(loop, main()), "late")
        self.assertLess(time.perf_counter() - t0, 20)

    def test_ready_replaced(self):
        import collections
        loop = asyncio.SelectorEventLoop()

        class Ready(collections.deque):
            appended = 0

            def append(self, x):
                Ready.appended += 1
                super().append(x)

        async def main():
            await turns(20)
            loop._ready = Ready(loop._ready)
            return await turns(20)

        self.assertEqual(run_on(loop, main()), 20)
        self.assertGreaterEqual(Ready.appended, 20)

    def test_call_soon_patched_between_turns(self):
        loop = asyncio.SelectorEventLoop()
        calls = []

        async def main():
            await turns(20)
            real = loop.call_soon

            def noted(cb, *args, context=None):
                calls.append(1)
                return real(cb, *args, context=context)

            loop.call_soon = noted
            await turns(20)
            del loop.call_soon
            n = len(calls)
            await turns(20)
            return n

        n = run_on(loop, main())
        self.assertGreaterEqual(n, 19)
        self.assertEqual(len(calls), n)

    def test_debug_switched_between_turns(self):
        loop = asyncio.SelectorEventLoop()

        async def main():
            await turns(20)
            loop.slow_callback_duration = 0.0
            with self.assertLogs("asyncio", "WARNING") as logs:
                loop.set_debug(True)
                await turns(5)
                loop.set_debug(False)
            await turns(20)
            return len(logs.output)

        self.assertGreaterEqual(run_on(loop, main()), 4)

    def test_task_factory_switched(self):
        loop = asyncio.SelectorEventLoop()
        made = []

        def factory(loop, coro, **kw):
            made.append(1)
            return asyncio.Task(coro, loop=loop, **kw)

        async def main():
            await asyncio.gather(*(turns(1) for _ in range(10)))
            loop.set_task_factory(factory)
            await asyncio.gather(*(turns(1) for _ in range(10)))
            loop.set_task_factory(None)
            await asyncio.gather(*(turns(1) for _ in range(10)))

        run_on(loop, main())
        self.assertEqual(len(made), 10)

    def test_two_loops_in_turn(self):
        a, b = asyncio.SelectorEventLoop(), asyncio.SelectorEventLoop()
        b.extra = 1
        try:
            for _ in range(20):
                self.assertEqual(a.run_until_complete(turns(3)), 3)
                self.assertEqual(b.run_until_complete(turns(3)), 3)
        finally:
            a.close()
            b.close()

    def test_traced_turns_see_the_lines(self):
        base = asyncio.base_events.__file__
        names = set()

        def tracer(frame, event, arg):
            names.add(frame.f_code.co_name)
            return None

        async def main():
            await turns(20)
            sys.settrace(tracer)
            try:
                await turns(5)
            finally:
                sys.settrace(None)

        old = sys.gettrace()
        try:
            run_on(asyncio.SelectorEventLoop(), main())
        finally:
            sys.settrace(old)
        self.assertIn("select", names)
        self.assertIn("_process_events", names)
        self.assertTrue(base)


class FutureStates(unittest.TestCase):
    """Futures and tasks of other classes, and with attributes."""

    def test_subclasses(self):
        class F(asyncio.Future):
            pass

        class S(asyncio.Future):
            __slots__ = ("a", "b")

        class T(asyncio.Task):
            def __init__(self, *a, tag=None, **k):
                self.tag = tag
                super().__init__(*a, **k)

        async def main():
            loop = asyncio.get_running_loop()
            out = []
            for _ in range(30):
                for cls in (asyncio.Future, F, S):
                    f = cls(loop=loop)
                    if cls is S:
                        f.a = "a"
                        f.b = [1]
                    loop.call_soon(f.set_result, cls.__name__)
                    out.append(await f)
                    if cls is S:
                        self.assertEqual((f.a, f.b), ("a", [1]))
                t = T(turns(2), loop=loop, tag="t")
                out.append(await t)
                self.assertEqual(t.tag, "t")
            return out

        self.assertEqual(asyncio.run(main()), ["Future", "F", "S", 2] * 30)

    def test_many_states_released(self):
        async def main():
            loop = asyncio.get_running_loop()
            keep = []
            for i in range(300):
                f = loop.create_future()
                f.set_result(i)
                if i % 7 == 0:
                    keep.append(f)
                del f
            g = [loop.create_future() for _ in range(50)]
            for i, f in enumerate(g):
                f.set_result(-i)
            return [f.result() for f in keep], [f.result() for f in g]

        a, b = asyncio.run(main())
        self.assertEqual(a, [i for i in range(300) if i % 7 == 0])
        self.assertEqual(b, [-i for i in range(50)])

    def test_uninitialized(self):
        class Lazy(asyncio.Future):
            def __init__(self):
                pass

        f = Lazy()
        for _ in range(20):
            with self.assertRaises(Exception):
                f.result()


if __name__ == "__main__":
    unittest.main()
