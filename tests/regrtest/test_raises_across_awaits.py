"""Exceptions that leave a coroutine for the frame awaiting it: who catches
them, what their tracebacks hold, and when what the frames held goes."""

import gc
import sys
import types
import unittest
import weakref

N = 400


def drive(co):
    sent = []
    try:
        while True:
            sent.append(co.send(None))
    except StopIteration as e:
        return e.value, sent


@types.coroutine
def pause(v=None):
    return (yield v)


class Log(list):
    pass


log = Log()


class Noisy:
    def __init__(self, name):
        self.name = name

    def __del__(self):
        log.append(self.name)


class Custom(Exception):
    def __init__(self, a, b=2):
        super().__init__(a)
        self.a, self.b = a, b


def plain_raise(x):
    y = x + 1
    raise ValueError(x)


async def raiser(x):
    raise ValueError(x)


async def raise_class():
    raise ValueError


async def raise_custom(x):
    raise Custom(x)


async def through(x):
    return await raiser(x)


async def through2(x):
    y = x
    z = await through(y)
    return z


async def calls(x):
    return plain_raise(x)


async def holds(name):
    kept = Noisy(name)
    raise KeyError(name)


async def cleans(x, out):
    try:
        return await raiser(x)
    finally:
        out.append(x)


async def wraps(x):
    try:
        return await raiser(x)
    except ValueError as e:
        raise TypeError("wrapped") from e


async def implicit(x):
    try:
        await raiser(x)
    except ValueError:
        raise KeyError(x)


async def again(x):
    try:
        await raiser(x)
    except ValueError:
        raise


async def named_again(x):
    try:
        await raiser(x)
    except ValueError as e:
        raise e


async def catches(x):
    try:
        plain_raise(x)
    except ValueError as e:
        return e.args[0]


async def catches_keeps(x, box):
    try:
        plain_raise(x)
    except ValueError as e:
        box.append(e)
    return x


async def catches_pauses(x):
    try:
        plain_raise(x)
    except ValueError as e:
        got = await pause(x)
        return e.args[0], got, sys.exception() is e


async def catches_raises(x):
    try:
        plain_raise(x)
    except ValueError:
        pass
    raise LookupError(x)


async def stops(x):
    raise StopIteration(x)


async def stops_async(x):
    raise StopAsyncIteration(x)


async def pauses_raises(x):
    await pause(x)
    raise ValueError(x)


def frames(tb):
    out = []
    while tb is not None:
        code = tb.tb_frame.f_code
        out.append((code.co_name, tb.tb_lineno - code.co_firstlineno))
        tb = tb.tb_next
    return out


class CatchTests(unittest.TestCase):
    def run_main(self, main, *args):
        return drive(main(*args))[0]

    def test_blind_clauses(self):
        async def main(n):
            seen = 0
            for i in range(n):
                try:
                    await raiser(i)
                except ValueError:
                    pass
                try:
                    await raise_class()
                except (KeyError, ValueError):
                    seen += 1
                try:
                    await through2(i)
                except Exception:
                    seen += 1
                try:
                    await calls(i)
                except:
                    seen += 1
            return seen

        self.assertEqual(self.run_main(main, N), 3 * N)

    def test_missed_clauses(self):
        async def inner(i):
            try:
                await raiser(i)
            except KeyError:
                return "wrong"
            return "wrong too"

        async def main(n):
            out = []
            for i in range(n):
                try:
                    out.append(await inner(i))
                except ValueError as e:
                    out.append(e.args)
            return out

        self.assertEqual(self.run_main(main, N), [(i,) for i in range(N)])

    def test_the_exception(self):
        async def main(n):
            for i in range(n):
                try:
                    await raise_custom(i)
                except Custom as e:
                    self.assertEqual((e.args, e.a, e.b), ((i,), i, 2))
                    self.assertIs(sys.exception(), e)
                    self.assertIsNone(e.__context__)
                    self.assertIsNone(e.__cause__)
                self.assertIsNone(sys.exception())

        self.run_main(main, N)

    def test_expressions(self):
        async def main(n):
            out = []
            for i in range(n):
                try:
                    out.append([1, i, await raiser(i)])
                except ValueError:
                    out.append(i)
                try:
                    out += {"a": await through(i)}
                except ValueError as e:
                    out.append(-e.args[0])
            return out

        want = [v for i in range(N) for v in (i, -i)]
        self.assertEqual(self.run_main(main, N), want)

    def test_finally(self):
        async def main(n):
            out = []
            for i in range(n):
                try:
                    await cleans(i, out)
                except ValueError:
                    out.append(None)
            return out

        want = [v for i in range(N) for v in (i, None)]
        self.assertEqual(self.run_main(main, N), want)

    def test_uncaught(self):
        async def main(n):
            for i in range(n):
                try:
                    await catches(i)
                except ValueError:
                    self.fail("caught already")
            await through2(n)

        try:
            drive(main(N))
        except ValueError as e:
            self.assertEqual(e.args, (N,))
            names = [name for name, _ in frames(e.__traceback__)]
        self.assertEqual(names[-4:], ["main", "through2", "through", "raiser"])

    def test_stops(self):
        async def main(n):
            for i in range(n):
                try:
                    await stops(i)
                except RuntimeError as e:
                    self.assertEqual(str(e), "coroutine raised StopIteration")
                    self.assertIs(type(e.__cause__), StopIteration)
                    self.assertEqual(e.__cause__.value, i)
                try:
                    await stops_async(i)
                except StopAsyncIteration as e:
                    self.assertEqual(e.args, (i,))

        self.run_main(main, N)

    def test_pauses(self):
        async def main(n):
            out = []
            for i in range(n):
                try:
                    await pauses_raises(i)
                except ValueError as e:
                    out.append(e.args[0])
                out.append(await catches_pauses(i))
            return out

        got, sent = drive(main(N))
        self.assertEqual(sent, [i for i in range(N) for _ in (0, 1)])
        self.assertEqual(
            got, [v for i in range(N) for v in (i, (i, None, True))])

    def test_a_loop_ends(self):
        class Counts:
            def __init__(self, n):
                self.n = n

            def __aiter__(self):
                return self

            async def __anext__(self):
                if not self.n:
                    raise StopAsyncIteration
                self.n -= 1
                if self.n == 77:
                    raise KeyError(self.n)
                return self.n

        async def main(n):
            out = []
            for i in range(n):
                async for v in Counts(i % 4):
                    out.append(v)
                else:
                    out.append("end")
            try:
                async for v in Counts(79):
                    out.append(v)
            except KeyError as e:
                out.append(e.args)
                self.assertEqual(
                    [f[0] for f in frames(e.__traceback__)],
                    ["main", "__anext__"])
            return out

        got = self.run_main(main, N)
        want = []
        for i in range(N):
            want += [*range(i % 4 - 1, -1, -1), "end"]
        self.assertEqual(got, want + [78, (77,)])

    def test_with_blocks(self):
        class Manager:
            def __init__(self, takes):
                self.takes = takes

            async def __aenter__(self):
                return self

            async def __aexit__(self, kind, value, tb):
                self.got = kind, value.args, frames(tb)[-1][0]
                return self.takes

        async def main(n):
            for i in range(n):
                manager = Manager(i % 2 == 0)
                try:
                    async with manager:
                        await raiser(i)
                    self.assertEqual(i % 2, 0)
                except ValueError as e:
                    self.assertEqual((i % 2, e.args), (1, (i,)))
                self.assertEqual(manager.got, (ValueError, (i,), "raiser"))

        self.run_main(main, N)

    def test_mixed_kinds(self):
        async def pick(i):
            kind = (ValueError, KeyError, OSError, Custom)[i % 4]
            raise kind(i)

        async def main(n):
            out = []
            for i in range(n):
                try:
                    await pick(i)
                except ValueError:
                    out.append("v")
                except (KeyError, OSError) as e:
                    out.append(type(e).__name__[0])
                except Exception as e:
                    out.append(e.b)
            return out

        self.assertEqual(
            self.run_main(main, N), ["v", "K", "O", 2] * (N // 4))


class TracebackTests(unittest.TestCase):
    def each(self, call, n=N):
        got = []

        async def main():
            for i in range(n):
                try:
                    await call(i)
                except Exception as e:
                    got.append(e)

        drive(main())
        self.assertEqual(len(got), n)
        return got

    def lines(self, call, want):
        shown = [frames(e.__traceback__)[1:] for e in self.each(call)]
        self.assertEqual(shown, [want] * N)

    def test_lines(self):
        self.lines(raiser, [("raiser", 1)])
        self.lines(through2, [("through2", 2), ("through", 1), ("raiser", 1)])
        self.lines(calls, [("calls", 1), ("plain_raise", 2)])
        self.lines(catches_raises, [("catches_raises", 5)])
        self.lines(implicit, [("implicit", 4)])
        self.lines(again, [("again", 2), ("raiser", 1)])
        self.lines(named_again,
                   [("named_again", 4), ("named_again", 2), ("raiser", 1)])
        self.lines(lambda i: cleans(i, []), [("cleans", 2), ("raiser", 1)])
        self.lines(wraps, [("wraps", 4)])

    def test_chains(self):
        for i, e in enumerate(self.each(wraps)):
            self.assertIs(type(e), TypeError)
            self.assertIs(e.__cause__, e.__context__)
            self.assertTrue(e.__suppress_context__)
            self.assertEqual(e.__cause__.args, (i,))
            self.assertEqual(frames(e.__cause__.__traceback__),
                             [("wraps", 2), ("raiser", 1)])
        for i, e in enumerate(self.each(implicit)):
            self.assertIs(type(e.__context__), ValueError)
            self.assertIsNone(e.__cause__)
            self.assertEqual(frames(e.__context__.__traceback__),
                             [("implicit", 2), ("raiser", 1)])
        for e in self.each(catches_raises):
            self.assertIsNone(e.__context__)

    def test_context_of_the_awaiting_handler(self):
        async def main(n):
            for i in range(n):
                try:
                    try:
                        raise KeyError(i)
                    except KeyError as first:
                        kept = first
                        await through(i)
                except ValueError as e:
                    self.assertIs(e.__context__, kept)
                    self.assertIsNone(kept.__context__)
                kept = None

        drive(main(N))

    def test_frames(self):
        for i, e in enumerate(self.each(through2)):
            tb = e.__traceback__.tb_next
            frame = tb.tb_frame
            self.assertEqual(frame.f_locals, {"x": i, "y": i})
            self.assertIs(frame.f_code, through2.__code__)
            self.assertIs(frame.f_globals, globals())
            self.assertIsNone(frame.f_back)
            self.assertIsNone(frame.f_generator)
            self.assertEqual(frame.f_lineno, tb.tb_lineno)
            frame.clear()
            self.assertEqual(frame.f_locals, {})
        for i, e in enumerate(self.each(calls)):
            tb = e.__traceback__.tb_next
            inner = tb.tb_next.tb_frame
            self.assertEqual(inner.f_locals, {"x": i, "y": i + 1})
            self.assertIs(inner.f_back, tb.tb_frame)
            self.assertIsNone(tb.tb_frame.f_back)

    def test_kept_by_the_body(self):
        box = []

        async def main(n):
            return [await catches_keeps(i, box) for i in range(n)]

        self.assertEqual(drive(main(N))[0], list(range(N)))
        for i, e in enumerate(box):
            self.assertEqual(frames(e.__traceback__),
                             [("catches_keeps", 2), ("plain_raise", 2)])
            frame = e.__traceback__.tb_frame
            self.assertEqual(frame.f_locals["x"], i)
            self.assertIs(frame.f_locals["box"], box)

    def test_seen_while_it_runs(self):
        async def looks(i):
            try:
                plain_raise(i)
            except ValueError as e:
                tb = e.__traceback__
                here = sys._getframe()
                self.assertIs(tb.tb_frame, here)
                self.assertIs(tb.tb_next.tb_frame.f_back, here)
                self.assertEqual(here.f_back.f_code.co_name, "main")
                self.assertIs(type(here.f_generator), types.CoroutineType)
            raise KeyError(i)

        async def main(n):
            for i in range(n):
                try:
                    await looks(i)
                except KeyError as e:
                    self.assertEqual(e.args, (i,))

        drive(main(N))

    def test_traced(self):
        seen = []

        def trace(frame, event, arg):
            name = frame.f_code.co_name
            if name in ("through", "raiser") and event != "line":
                kind = arg and event == "exception" and arg[0].__name__
                seen.append((name, event, kind))
            return trace

        async def main(n):
            for i in range(n):
                try:
                    await through(i)
                except ValueError:
                    pass

        drive(main(N))
        old = sys.gettrace()
        sys.settrace(trace)
        try:
            drive(main(2))
        finally:
            sys.settrace(old)
        once = [("through", "call", None), ("raiser", "call", None),
                ("raiser", "exception", "ValueError"),
                ("raiser", "return", None),
                ("through", "exception", "ValueError"),
                ("through", "return", None)]
        self.assertEqual(seen, once * 2)


class LifetimeTests(unittest.TestCase):
    def test_locals_go_with_the_exception(self):
        async def main(n):
            for i in range(n):
                del log[:]
                try:
                    await holds(i)
                except KeyError:
                    pass
                self.assertEqual(log, [i])
                del log[:]
                try:
                    await holds(i)
                except KeyError as e:
                    self.assertEqual(log, [])
                self.assertEqual(log, [i])

        drive(main(N))

    def test_arguments_go(self):
        async def takes(a, *rest, **named):
            raise ValueError

        async def main(n):
            for i in range(n):
                del log[:]
                try:
                    await takes(Noisy("a"), Noisy("b"), c=Noisy("c"))
                except ValueError:
                    pass
                self.assertEqual(sorted(log), ["a", "b", "c"])

        drive(main(N))

    def test_functions_go(self):
        async def main(n):
            for i in range(n):
                async def once():
                    raise ValueError(i)

                ref = weakref.ref(once)
                try:
                    await once()
                except ValueError:
                    pass
                del once
                self.assertIsNone(ref())

        drive(main(N))

    def test_nothing_is_left(self):
        async def main(n):
            for i in range(n):
                for call in raiser, through2, calls, again, implicit, wraps:
                    try:
                        await call(i)
                    except Exception:
                        pass

        drive(main(50))
        gc.collect()
        before = len(gc.get_objects())
        drive(main(N))
        gc.collect()
        self.assertLess(len(gc.get_objects()) - before, 60)

    def test_depth(self):
        async def down(k):
            if not k:
                raise ValueError
            await down(k - 1)

        async def forever():
            await forever()

        async def main(n):
            for i in range(n):
                try:
                    await down(i % 60)
                except ValueError as e:
                    if i % 7 == 0:
                        self.assertEqual(
                            len(frames(e.__traceback__)), i % 60 + 2)

        drive(main(N))
        for _ in range(3):
            with self.assertRaises(RecursionError):
                drive(forever())
        drive(main(N))


if __name__ == "__main__":
    unittest.main()
