"""``await`` of objects by what their ``__await__`` is and returns, and
``async for`` loops that end or fail, in hot code and in cold."""

import inspect
import sys
import types
import unittest

N = 400


@types.coroutine
def park(v):
    return (yield v)


def drive(co, answer=None):
    seen = []
    try:
        v = None
        while True:
            seen.append(co.send(v))
            v = answer
    except StopIteration as e:
        return e.value, seen


def names(e):
    t, out = e.__traceback__, []
    while t is not None:
        out.append(t.tb_frame.f_code.co_name)
        t = t.tb_next
    return out


class ByCoroutine:
    """``__await__`` hands on a coroutine's."""

    def __init__(self, f, *args):
        self.f = f
        self.args = args

    def __await__(self):
        return self.f(*self.args).__await__()


class ByIterator:
    def __init__(self, items):
        self.items = items

    def __await__(self):
        return iter(self.items)


class ByCall:
    def __init__(self, f):
        self.f = f

    def __await__(self):
        return self.f()


class Stepper:
    """An iterator of its own."""

    def __init__(self, n):
        self.n = n

    def __await__(self):
        return self

    def __next__(self):
        if self.n == 0:
            raise StopIteration("over")
        self.n -= 1
        return self.n


async def plain(x):
    return x + 1


async def parked(x):
    return x, await park(x)


async def fails(x):
    raise LookupError(x)


class CoroutineWrappers(unittest.TestCase):
    def test_values(self):
        async def main(n):
            total = 0
            for i in range(n):
                total += await ByCoroutine(plain, i)
            return total

        for n in (1, 3, N):
            self.assertEqual(drive(main(n)), (sum(range(1, n + 1)), []))

    def test_suspensions(self):
        async def main(n):
            return [await ByCoroutine(parked, i) for i in range(n)]

        value, seen = drive(main(N), "r")
        self.assertEqual(value, [(i, "r") for i in range(N)])
        self.assertEqual(seen, list(range(N)))

    def test_raises(self):
        async def main(n):
            caught = []
            for i in range(n):
                try:
                    await ByCoroutine(fails, i)
                except LookupError as e:
                    caught.append((e.args[0], names(e)))
            return caught

        value, _ = drive(main(N))
        self.assertEqual(value, [(i, ["main", "fails"]) for i in range(N)])

    def test_what_the_waiting_one_shows(self):
        async def main():
            return await ByCoroutine(parked, 1)

        for _ in range(60):
            c = main()
            c.send(None)
            it = c.cr_await
            self.assertEqual(type(it).__name__, "coroutine_wrapper")
            self.assertFalse(hasattr(it, "cr_await"))
            self.assertEqual(inspect.getcoroutinestate(c), "CORO_SUSPENDED")
            with self.assertRaises(StopIteration) as stop:
                it.send(5)
            self.assertEqual(stop.exception.value, (1, 5))
            with self.assertRaises(RuntimeError):
                c.send(7)

    def test_throw_and_close(self):
        async def main():
            return await ByCoroutine(parked, 1)

        for _ in range(60):
            c = main()
            c.send(None)
            try:
                c.throw(KeyError(3))
            except KeyError as e:
                self.assertEqual(names(e)[-3:], ["main", "parked", "park"])
            else:
                self.fail("not raised")
            c = main()
            c.send(None)
            c.close()
            self.assertIsNone(c.cr_await)
            self.assertIsNone(c.cr_frame)

    def test_a_coroutine_something_holds(self):
        async def main(k):
            return await ByCall(k.__await__)

        for _ in range(60):
            k = parked(4)
            first, second = main(k), main(k)
            self.assertEqual(first.send(None), 4)
            with self.assertRaises(StopIteration):
                second.send(None)
            with self.assertRaises(RuntimeError):
                first.send(3)


class OtherIterators(unittest.TestCase):
    def test_built_in_iterators(self):
        async def main(n):
            out = []
            for i in range(n):
                out.append(await ByIterator((i, i + 1)))
            return out

        value, seen = drive(main(N))
        self.assertEqual(value, [None] * N)
        self.assertEqual(seen, [j for i in range(N) for j in (i, i + 1)])

    def test_iterators_of_their_own(self):
        async def main(n):
            return [await Stepper(2) for _ in range(n)]

        self.assertEqual(drive(main(N)), (["over"] * N, [1, 0] * N))

    def test_not_iterators(self):
        async def main(f, n):
            texts = set()
            for _ in range(n):
                try:
                    await ByCall(f)
                except TypeError as e:
                    texts.add(str(e))
            return texts

        made = []

        def coroutine():
            made.append(plain(1))
            return made[-1]

        for n in (1, N):
            for f, text in (
                (lambda: 5, "__await__() returned non-iterator of type 'int'"),
                (lambda: [], "__await__() returned non-iterator of type 'list'"),
                (coroutine, "__await__() returned a coroutine"),
            ):
                self.assertEqual(drive(main(f, n))[0], {text})
        for c in made:
            c.close()

    def test_one_site_all_kinds(self):
        async def main(n):
            out = []
            for i in range(n):
                k = i % 4
                x = (
                    ByCoroutine(plain, i)
                    if k == 0
                    else ByIterator(())
                    if k == 1
                    else Stepper(0)
                    if k == 2
                    else plain(i)
                )
                out.append(await x)
            return out

        value, _ = drive(main(N))
        self.assertEqual(value[-4:], [N - 3, None, "over", N])

    def test_an_await_that_raises(self):
        def bad():
            raise OSError("no")

        async def main(n):
            count = 0
            for _ in range(n):
                try:
                    await ByCall(bad)
                except OSError as e:
                    count += names(e) == ["main", "__await__", "bad"]
            return count

        self.assertEqual(drive(main(N))[0], N)


class Steps:
    def __init__(self, n, end=StopAsyncIteration):
        self.i = 0
        self.n = n
        self.end = end

    def __aiter__(self):
        return self

    async def __anext__(self):
        if self.i == self.n:
            raise self.end
        self.i += 1
        return self.i


class AsyncForEnds(unittest.TestCase):
    def test_it_ends(self):
        async def main(n):
            total = 0
            for _ in range(n):
                async for x in Steps(3):
                    total += x
                else:
                    total += 100
            return total

        self.assertEqual(drive(main(N))[0], 106 * N)

    def test_nested_and_kept(self):
        async def main(n):
            kept = Steps(n)
            out = 0
            async for x in kept:
                async for y in Steps(2):
                    out += x * y
            return out, kept.i

        self.assertEqual(drive(main(N))[0], (3 * N * (N + 1) // 2, N))

    def test_another_exception_has_one_entry(self):
        async def main(n):
            out = []
            for _ in range(n):
                try:
                    async for _ in Steps(1, KeyError):
                        pass
                except KeyError as e:
                    out.append(names(e))
            return out

        for n in (1, N):
            self.assertEqual(drive(main(n))[0], [["main", "__anext__"]] * n)

    def test_while_handling(self):
        async def main(n):
            out = []
            for i in range(n):
                try:
                    raise ValueError(i)
                except ValueError as e:
                    async for _ in Steps(1):
                        pass
                    out.append(sys.exception() is e)
            return all(out) and sys.exception() is None

        self.assertTrue(drive(main(N))[0])

    def test_a_trace_function_sees_one_event(self):
        async def main():
            async for _ in Steps(0, KeyError):
                pass

        events = []

        def trace(frame, event, arg):
            if frame.f_code.co_name == "main" and event == "exception":
                events.append(arg[0])
            return trace

        old = sys.gettrace()
        sys.settrace(trace)
        try:
            main().send(None)
        except KeyError:
            pass
        finally:
            sys.settrace(old)
        self.assertEqual(events, [KeyError])

    def test_stop_iteration_becomes_a_runtime_error(self):
        async def stops(kind):
            raise kind("x")

        async def main(n):
            out = set()
            for i in range(n):
                try:
                    await stops(StopIteration if i % 2 else StopAsyncIteration)
                except (RuntimeError, StopAsyncIteration) as e:
                    out.add((type(e).__name__, str(e), repr(e.__cause__)))
            return out

        self.assertEqual(
            drive(main(N))[0],
            {
                (
                    "RuntimeError",
                    "coroutine raised StopIteration",
                    "StopIteration('x')",
                ),
                ("StopAsyncIteration", "x", "None"),
            },
        )


if __name__ == "__main__":
    unittest.main()
