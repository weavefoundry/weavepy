"""The event loop's timers: call_later, call_at, cancel, and their heap."""

import asyncio
import contextvars
import gc
import random
import unittest
import weakref
from unittest import mock


class Base(unittest.TestCase):
    def setUp(self):
        self.loop = asyncio.SelectorEventLoop()
        self.addCleanup(self.loop.close)


class Methods(Base):
    def test_handle(self):
        loop = self.loop
        for i in range(50):
            t0 = loop.time()
            h = loop.call_later(10, print, 1, "two")
            self.assertIs(type(h), asyncio.TimerHandle)
            self.assertIsInstance(h, asyncio.Handle)
            self.assertGreaterEqual(h.when(), t0 + 10)
            self.assertFalse(h.cancelled())
            self.assertTrue(h._scheduled)
            self.assertIs(h._loop, loop)
            self.assertEqual(h._args, (1, "two"))
            self.assertIs(h._callback, print)
            self.assertIsNone(h._source_traceback)
            self.assertIn("when=", repr(h))
            self.assertIn("print", repr(h))
            self.assertEqual(hash(h), hash(h.when()))
            self.assertIsNone(h.cancel())
            self.assertTrue(h.cancelled())
            self.assertIsNone(h._callback)
            self.assertIsNone(h._args)
            self.assertIn("cancelled", repr(h))
            n = loop._timer_cancelled_count
            self.assertEqual(n, i + 1)
            h.cancel()
            self.assertEqual(loop._timer_cancelled_count, n)

    def test_comparisons(self):
        loop = self.loop
        a, b = loop.call_at(5.0, print), loop.call_at(6.0, print)
        c = loop.call_at(5.0, print)
        self.assertTrue(a < b and b > a and a <= c and a >= c and a == c)
        self.assertTrue(a != b)
        with self.assertRaises(TypeError):
            a < 5

    def test_kinds_of_time(self):
        loop = self.loop
        for when in (1, 2.5, True, -3, float("inf"), 10 ** 30):
            h = loop.call_at(when, print)
            self.assertEqual(h.when(), when)
            self.assertIs(type(h.when()), type(when))
        for delay in (0, 1, -1, 2.5, True, 10 ** 12):
            t0 = loop.time()
            h = loop.call_later(delay, print)
            self.assertIs(type(h.when()), float)
            self.assertGreaterEqual(h.when(), t0 + delay)
            self.assertLess(h.when(), loop.time() + delay + 1)

    def test_errors(self):
        loop = self.loop
        for _ in range(5):
            with self.assertRaises(TypeError):
                loop.call_later(None, print)
            with self.assertRaises(TypeError):
                loop.call_at(None, print)
            with self.assertRaises(TypeError):
                loop.call_later(1)
            with self.assertRaises(TypeError):
                loop.call_at(1.0)
            with self.assertRaises(TypeError):
                loop.call_later("1", print)
            with self.assertRaises(TypeError):
                loop.call_later(1, print, key=2)
            with self.assertRaises(TypeError):
                loop.call_at(1.0, print, context=None, other=1)
        other = asyncio.new_event_loop()
        other.close()
        with self.assertRaises(RuntimeError):
            other.call_later(1, print)
        with self.assertRaises(RuntimeError):
            other.call_at(1.0, print)

    def test_keywords(self):
        loop = self.loop
        h = loop.call_later(delay=3, callback=print)
        self.assertIs(h._callback, print)
        h = loop.call_at(when=3.0, callback=len, context=None)
        self.assertEqual((h.when(), h._callback), (3.0, len))

    def test_context(self):
        loop = self.loop
        var = contextvars.ContextVar("v", default=0)
        seen = []

        def note():
            seen.append(var.get())

        ctx = contextvars.copy_context()
        ctx.run(var.set, 7)
        var.set(3)
        loop.call_later(0, note)
        loop.call_later(0, note, context=ctx)
        var.set(4)
        h = loop.call_later(0.001, note)
        self.assertIsInstance(h.get_context(), contextvars.Context)
        self.assertEqual(h.get_context()[var], 4)
        var.set(5)
        loop.call_later(0.01, loop.stop)
        loop.run_forever()
        self.assertEqual(seen, [3, 7, 4])

    def test_cancel_releases(self):
        class Thing:
            def method(self):
                pass

        for _ in range(50):
            x = Thing()
            r = weakref.ref(x)
            h = self.loop.call_later(100, x.method, x)
            del x
            self.assertIsNotNone(r())
            h.cancel()
            if r() is not None:
                gc.collect()
            self.assertIsNone(r())

    def test_debug_mode(self):
        loop = self.loop
        loop.set_debug(True)
        h = loop.call_later(1, print)
        self.assertTrue(h._source_traceback)
        self.assertEqual(h._source_traceback[-1].name, "test_debug_mode")
        h.cancel()
        self.assertIn("print", repr(h))
        with self.assertRaises(TypeError):
            loop.call_later(1, 5)
        loop.set_debug(False)
        self.assertIsNone(loop.call_later(1, print)._source_traceback)


class Heap(Base):
    def heap_ok(self, heap):
        return all(not heap[i] < heap[(i - 1) >> 1]
                   for i in range(1, len(heap)))

    def test_shape_matches_heapq(self):
        import heapq
        rnd = random.Random(5)
        for size in (1, 2, 3, 7, 20, 64, 130):
            del self.loop._scheduled[:]
            mine = []
            for _ in range(size):
                w = float(rnd.randrange(size))
                h = self.loop.call_at(1e9 + w, print, w)
                heapq.heappush(mine, (1e9 + w, id(h)))
                self.assertTrue(h._scheduled)
            got = self.loop._scheduled
            self.assertTrue(self.heap_ok(got))
            self.assertEqual(sorted(h.when() for h in got),
                             sorted(w for w, _ in mine))

    def test_mixed_when_types(self):
        rnd = random.Random(6)
        for _ in range(100):
            w = rnd.randrange(1000)
            self.loop.call_at(float(w) if w % 2 else w, print)
        self.assertTrue(self.heap_ok(self.loop._scheduled))

    def test_due_in_order(self):
        rnd = random.Random(7)
        seen = []

        async def main():
            loop = asyncio.get_running_loop()
            for _ in range(5):
                seen.clear()
                now = loop.time()
                whens = [now - rnd.random() for _ in range(60)]
                hs = [loop.call_at(w, seen.append, w) for w in whens]
                dropped = rnd.sample(range(60), 20)
                for i in dropped:
                    hs[i].cancel()
                    whens[i] = None
                await asyncio.sleep(0)
                await asyncio.sleep(0)
                self.assertEqual(seen, sorted(w for w in whens if w))
                self.assertEqual(loop._scheduled, [])
                self.assertFalse(any(h._scheduled for h in hs))

        self.loop.run_until_complete(main())

    def test_equal_times_keep_heap_order(self):
        import heapq

        class T:
            def __init__(self, i):
                self.i = i

            def __lt__(self, other):
                return False

        for n in (1, 2, 5, 9, 33):
            model = []
            for i in range(n):
                heapq.heappush(model, T(i))
            want = [heapq.heappop(model).i for _ in range(n)]
            seen = []
            at = self.loop.time() - 1
            for i in range(n):
                self.loop.call_at(at, seen.append, i)
            self.loop.call_soon(self.loop.stop)
            self.loop.run_forever()
            self.loop.call_soon(self.loop.stop)
            self.loop.run_forever()
            self.assertEqual(seen, want)

    def test_foreign_entries(self):
        class Late(asyncio.TimerHandle):
            pass

        loop = self.loop
        import heapq
        seen = []
        ctx = contextvars.copy_context()
        for i in range(10):
            at = loop.time() - 10 + i
            if i % 3:
                loop.call_at(at, seen.append, i)
            else:
                h = Late(at, seen.append, (i,), loop, ctx)
                heapq.heappush(loop._scheduled, h)
                h._scheduled = True
        for _ in range(2):
            loop.call_soon(loop.stop)
            loop.run_forever()
        self.assertEqual(seen, list(range(10)))


class Overridden(unittest.TestCase):
    def run_on(self, loop, coro):
        try:
            return loop.run_until_complete(coro)
        finally:
            loop.close()

    async def sleeps(self, n=20):
        for _ in range(n):
            await asyncio.sleep(0.0001)

    def test_call_at(self):
        class Loop(asyncio.SelectorEventLoop):
            calls = 0

            def call_at(self, when, callback, *args, context=None):
                Loop.calls += 1
                return super().call_at(when, callback, *args, context=context)

        self.run_on(Loop(), self.sleeps())
        self.assertGreaterEqual(Loop.calls, 20)

    def test_time(self):
        class Loop(asyncio.SelectorEventLoop):
            shift = 1000

            def time(self):
                return super().time() + self.shift

        loop = Loop()
        t = super(Loop, loop).time()
        self.assertGreaterEqual(loop.call_later(1, print).when(), t + 1001)
        self.run_on(loop, self.sleeps())

    def test_timer_handle_cancelled(self):
        class Loop(asyncio.SelectorEventLoop):
            calls = 0

            def _timer_handle_cancelled(self, handle):
                Loop.calls += 1
                super()._timer_handle_cancelled(handle)

        loop = Loop()
        for _ in range(20):
            loop.call_later(1, print).cancel()
        self.assertEqual((Loop.calls, loop._timer_cancelled_count), (20, 20))
        loop.close()

    def test_on_the_instance(self):
        loop = asyncio.SelectorEventLoop()
        for _ in range(10):
            loop.call_later(1, print).cancel()
        calls = []
        real = loop.call_at
        loop.call_at = lambda *a, **k: (calls.append(1), real(*a, **k))[1]
        loop.call_later(1, print)
        self.assertEqual(calls, [1])
        del loop.call_at
        loop.time = lambda: 50.0
        self.assertEqual(loop.call_later(1, print).when(), 51.0)
        del loop.time
        loop.close()

    def test_handle_class_replaced(self):
        class Mine(asyncio.TimerHandle):
            pass

        loop = asyncio.SelectorEventLoop()
        self.assertIs(type(loop.call_later(1, print)), asyncio.TimerHandle)
        with mock.patch.object(asyncio.events, "TimerHandle", Mine):
            self.assertIs(type(loop.call_later(1, print)), Mine)
            self.assertIs(type(loop.call_at(1.0, print)), Mine)
        self.assertIs(type(loop.call_later(1, print)), asyncio.TimerHandle)
        loop.close()

    def test_cancel_override(self):
        class Mine(asyncio.TimerHandle):
            log = []

            def cancel(self):
                Mine.log.append("mine")
                super().cancel()

        loop = asyncio.SelectorEventLoop()
        h = Mine(1.0, print, (), loop)
        h.cancel()
        self.assertTrue(h.cancelled())
        self.assertEqual(Mine.log, ["mine"])
        loop.close()


class Waits(unittest.TestCase):
    def test_timeouts(self):
        async def main():
            out = []
            for i in range(30):
                try:
                    async with asyncio.timeout(0.001 if i % 3 == 0 else 10):
                        await asyncio.sleep(5 if i % 3 == 0 else 0)
                    out.append("ok")
                except TimeoutError:
                    out.append("late")
            for i in range(30):
                out.append(await asyncio.wait_for(asyncio.sleep(0, i), 10))
            return out

        self.assertEqual(asyncio.run(main()),
                         ["late", "ok", "ok"] * 10 + list(range(30)))

    def test_many_sleepers(self):
        async def main():
            order = []

            async def one(i):
                await asyncio.sleep((i * 7 % 50) / 2000)
                order.append(i * 7 % 50)

            await asyncio.gather(*(one(i) for i in range(50)))
            return order

        order = asyncio.run(main())
        self.assertEqual(sorted(order), list(range(50)))

    def test_callback_errors(self):
        loop = asyncio.SelectorEventLoop()
        seen = []
        loop.set_exception_handler(lambda l, c: seen.append(c))

        def bad(i):
            raise ValueError(i)

        for i in range(5):
            loop.call_at(loop.time() - 5 + i, bad, i)
        loop.call_later(0.005, loop.stop)
        loop.run_forever()
        loop.close()
        self.assertEqual([c["exception"].args[0] for c in seen],
                         list(range(5)))
        self.assertTrue(all(isinstance(c["handle"], asyncio.TimerHandle)
                            for c in seen))

    def test_callback_exits(self):
        loop = asyncio.SelectorEventLoop()

        def leave():
            raise SystemExit(3)

        seen = []
        loop.call_soon(seen.append, 1)
        loop.call_soon(leave)
        loop.call_soon(seen.append, 2)
        with self.assertRaises(SystemExit):
            loop.run_forever()
        self.assertEqual(seen, [1])
        loop.call_soon(loop.stop)
        loop.run_forever()
        self.assertEqual(seen, [1, 2])
        loop.close()

    def test_ready_handles_cancelled_by_others(self):
        loop = asyncio.SelectorEventLoop()
        seen = []
        hs = []

        def first():
            hs[1].cancel()
            loop.call_soon(seen.append, "next turn")

        hs.append(loop.call_soon(first))
        hs.append(loop.call_soon(seen.append, "no"))
        hs.append(loop.call_soon(seen.append, "yes"))
        loop.call_soon(loop.stop)
        loop.run_forever()
        self.assertEqual(seen, ["yes"])
        loop.call_soon(loop.stop)
        loop.run_forever()
        self.assertEqual(seen, ["yes", "next turn"])
        loop.close()

    def test_finalizers_run_between_handles(self):
        loop = asyncio.SelectorEventLoop()
        log = []

        class D:
            def __init__(self, n):
                self.n = n

            def __del__(self):
                log.append(-self.n)

            def run(self):
                log.append(self.n)

        for i in range(1, 6):
            loop.call_soon(D(i).run)
        loop.call_soon(loop.stop)
        loop.run_forever()
        self.assertEqual(log, [1, -1, 2, -2, 3, -3, 4, -4, 5, -5])
        loop.close()


if __name__ == "__main__":
    unittest.main()
