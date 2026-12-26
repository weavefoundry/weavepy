"""Awaits of native asyncio futures and tasks in loops hot enough to
compile, and the poll selector's registrations."""

import asyncio
import errno
import select
import selectors
import socket
import threading
import time
import unittest

N = 2000


class OwnAwait(asyncio.Future):
    def __await__(self):
        yield from ()
        return "own"


class PlainSub(asyncio.Future):
    pass


class NativeAwaitTests(unittest.TestCase):
    def test_done_and_pending_futures(self):
        async def main():
            loop = asyncio.get_running_loop()
            total = 0
            for i in range(N):
                f = loop.create_future()
                f.set_result(i)
                total += await f
                g = loop.create_future()
                loop.call_soon(g.set_result, 1)
                total += await g
                h = PlainSub(loop=loop)
                loop.call_soon(h.set_result, 2)
                total += await h
            return total

        self.assertEqual(asyncio.run(main()), N * (N - 1) // 2 + 3 * N)

    def test_tasks(self):
        async def child(i):
            await asyncio.sleep(0)
            return i

        async def main():
            total = 0
            for i in range(N):
                total += await asyncio.create_task(child(i))
            return total

        self.assertEqual(asyncio.run(main()), N * (N - 1) // 2)

    def test_exceptions_and_cancellation(self):
        async def main():
            loop = asyncio.get_running_loop()
            caught = cancelled = 0
            for i in range(N):
                f = loop.create_future()
                if i % 2:
                    f.set_exception(ValueError(i))
                else:
                    loop.call_soon(f.set_exception, KeyError(i))
                try:
                    await f
                except (ValueError, KeyError):
                    caught += 1
                g = loop.create_future()
                loop.call_soon(g.cancel)
                try:
                    await g
                except asyncio.CancelledError:
                    cancelled += 1
            return caught, cancelled

        self.assertEqual(asyncio.run(main()), (N, N))

    def test_own_await(self):
        async def main():
            loop = asyncio.get_running_loop()
            out = set()
            for i in range(N):
                out.add(await OwnAwait(loop=loop))
            return out

        self.assertEqual(asyncio.run(main()), {"own"})

    def test_await_outside_task(self):
        async def waits(f):
            return await f

        loop = asyncio.new_event_loop()
        try:
            f = loop.create_future()
            coro = waits(f)
            self.assertIs(coro.send(None), f)
            f.set_result(5)
            with self.assertRaises(StopIteration) as cm:
                coro.send(None)
            self.assertEqual(cm.exception.value, 5)
        finally:
            loop.close()


class PollTests(unittest.TestCase):
    @unittest.skipUnless(hasattr(select, "poll"), "needs select.poll")
    def test_poll_registrations(self):
        a, b = socket.socketpair()
        try:
            polls = [select.poll() for _ in range(3)]
            for p in polls:
                p.register(a, select.POLLIN)
            for _ in range(N):
                for p in polls:
                    self.assertEqual(p.poll(0), [])
            b.send(b"x")
            for p in polls:
                self.assertEqual(p.poll(1000), [(a.fileno(), select.POLLIN)])
            polls[1].unregister(a)
            self.assertEqual(polls[1].poll(0), [])
            self.assertEqual(polls[2].poll(0), [(a.fileno(), select.POLLIN)])
        finally:
            a.close()
            b.close()

    @unittest.skipUnless(hasattr(selectors, "PollSelector"), "needs PollSelector")
    def test_poll_selector_loop(self):
        async def main():
            total = 0
            for i in range(N):
                await asyncio.sleep(0)
                total += i
            return total

        policy_loop = asyncio.SelectorEventLoop(selectors.PollSelector())
        try:
            self.assertEqual(policy_loop.run_until_complete(main()), N * (N - 1) // 2)
        finally:
            policy_loop.close()

    def test_zero_timeout_errors(self):
        # A zero timeout's single pass reports a bad descriptor once (a
        # kqueue's change is applied by that pass alone). The selectors are
        # made first, so that none reuses the closed descriptor's number.
        kq = select.kqueue() if hasattr(select, "kqueue") else None
        sel = selectors.KqueueSelector() if kq is not None else None
        p = select.poll() if hasattr(select, "poll") else None
        r, w = socket.socketpair()
        bad = r.fileno()
        r.close()
        w.close()
        try:
            if kq is not None:
                ev = select.kevent(bad, select.KQ_FILTER_READ, select.KQ_EV_ADD)
                with self.assertRaises(OSError) as cm:
                    kq.control([ev], 0, 0)
                self.assertEqual(cm.exception.errno, errno.EBADF)
                with self.assertRaises(OSError):
                    sel.register(bad, selectors.EVENT_READ)
                with self.assertRaises(KeyError):
                    sel.get_key(bad)
            if p is not None:
                p.register(bad, select.POLLIN)
                # (poll reports a closed descriptor as an event.)
                self.assertEqual(p.poll(0), [(bad, select.POLLNVAL)])
            self.assertEqual(select.select([], [], [], 0), ([], [], []))
        finally:
            if kq is not None:
                kq.close()
                sel.close()

    def test_busy_loop_lets_threads_run(self):
        # A loop whose every turn polls with a zero timeout must still let
        # a thread waiting for the interpreter run.
        state = {"count": 0, "stop": False}

        def worker():
            while not state["stop"] and state["count"] < 200:
                state["count"] += 1
                time.sleep(0)

        async def main():
            t = threading.Thread(target=worker)
            t.start()
            deadline = time.monotonic() + 60
            while state["count"] < 200 and time.monotonic() < deadline:
                await asyncio.sleep(0)
            state["stop"] = True
            t.join()
            return state["count"]

        self.assertEqual(asyncio.run(main()), 200)

        async def executor():
            loop = asyncio.get_running_loop()
            total = 0
            for i in range(20):
                total += await loop.run_in_executor(None, sum, range(i))
            return total

        self.assertEqual(asyncio.run(executor()), sum(sum(range(i)) for i in range(20)))


if __name__ == "__main__":
    unittest.main()
