"""Errors that leave a generator's body, seen by whoever resumed it.

Compiled code unwinds such a body without running its hidden handler (the
one that turns a StopIteration into a RuntimeError), and hands the error to
the consumer. The traceback, the generator, and what's released when must be
what they'd be anywhere else.
"""

import gc
import sys
import traceback
import unittest
import weakref

ROUNDS = 400


def fails(x, log=None):
    y = [x]
    1 < "a"
    yield y


def fails_later(x):
    yield x
    yield x + 1
    raise ValueError(x)


def stops(x):
    yield x
    raise StopIteration(x)


def passes(x):
    for y in fails_later(x):
        yield y


def delegates(x):
    yield from fails_later(x)


def deep(n):
    if n:
        yield from deep(n - 1)
    else:
        raise KeyError(n)


def consume_for(make, out):
    for v in make:
        out.append(v)


def consume_next(make, out):
    while True:
        out.append(next(make))


def consume_default(make, out):
    while True:
        out.append(next(make, None))


def consume_send(make, out):
    out.append(next(make))
    while True:
        out.append(make.send(None))


def consume_list(make, out):
    out.extend(list(make))


def consume_star(make, out):
    out.extend([*make])


def consume_sum(make, out):
    sum(make)


def consume_unpack(make, out):
    a, b, c = make


def consume_zip(make, out):
    for a, b in zip(range(9), make):
        out.append(b)


def consume_map(make, out):
    for v in map(lambda v: v, make):
        out.append(v)


def consume_enumerate(make, out):
    for i, v in enumerate(make):
        out.append(v)


def consume_expression(make, out):
    out.extend(v for v in make)


CONSUMERS = [
    (consume_for, [5, 6]), (consume_next, [5, 6]), (consume_default, [5, 6]),
    (consume_send, [5, 6]), (consume_list, []), (consume_star, []),
    (consume_sum, []), (consume_unpack, []), (consume_zip, [5, 6]),
    (consume_map, [5, 6]), (consume_enumerate, [5, 6]),
    (consume_expression, None),
]


def names(error):
    return [f.name for f in traceback.extract_tb(error.__traceback__)]


class GeneratorErrorTests(unittest.TestCase):
    def test_each_consumer(self):
        for make, inner in ((fails_later, ["fails_later"]),
                            (passes, ["passes", "fails_later"]),
                            (delegates, ["delegates", "fails_later"])):
            for consume, expected in CONSUMERS:
                with self.subTest(make=make.__name__, by=consume.__name__):
                    for i in range(ROUNDS):
                        out = []
                        gen = make(5)
                        try:
                            consume(gen, out)
                        except ValueError as e:
                            error = e
                        else:
                            self.fail("nothing raised")
                        self.assertEqual(error.args, (5,))
                        if expected is not None:
                            self.assertEqual(out, expected)
                        self.assertIsNone(gen.gi_frame)
                        self.assertFalse(gen.gi_running)
                        self.assertEqual(list(gen), [])
                        self.assertIsNone(error.__context__)
                        self.assertIsNone(sys.exception())
                    found = names(error)
                    self.assertEqual(found[:2],
                                     ["test_each_consumer", consume.__name__])
                    self.assertEqual(found[-len(inner):], inner)

    def test_clauses_that_ignore_the_error(self):
        def by_for(x):
            try:
                for v in fails(x):
                    pass
            except TypeError:
                return 1

        def by_next(x):
            r = 0
            try:
                r = next(fails(x))
            except (KeyError, TypeError):
                r += 3
            return r

        def by_list(x):
            try:
                return list(fails(x))
            except Exception:
                pass
            return 2

        def by_default(x):
            try:
                return next(fails(x), 7)
            except TypeError:
                return x

        for i in range(ROUNDS):
            self.assertEqual(
                (by_for(i), by_next(i), by_list(i), by_default(i)),
                (1, 3, 2, i))

    def test_clause_for_another_error(self):
        def function(x):
            try:
                for v in fails(x):
                    pass
            except KeyError:
                return 1
            finally:
                done.append(x)

        done = []
        for i in range(ROUNDS):
            with self.assertRaises(TypeError) as caught:
                function(i)
            self.assertIn("'<' not supported", str(caught.exception))
        self.assertEqual(done, list(range(ROUNDS)))

    def test_stop_iteration_is_replaced(self):
        for consume in (consume_for, consume_list, consume_next):
            for i in range(ROUNDS):
                with self.assertRaises(RuntimeError) as caught:
                    consume(stops(i), [])
                self.assertEqual(str(caught.exception),
                                 "generator raised StopIteration")
                self.assertIs(type(caught.exception.__cause__),
                              StopIteration)

    def test_deep_delegation(self):
        for i in range(ROUNDS):
            try:
                list(deep(6))
            except KeyError as e:
                error = e
            self.assertEqual(names(error), ["test_deep_delegation"]
                             + ["deep"] * 7)

    def test_frames_of_the_traceback(self):
        for i in range(ROUNDS):
            try:
                for v in fails(i):
                    pass
            except TypeError as e:
                entry = e.__traceback__.tb_next
                self.assertIs(entry.tb_frame.f_code, fails.__code__)
                self.assertEqual(
                    entry.tb_lineno - fails.__code__.co_firstlineno, 2)
                self.assertEqual(entry.tb_frame.f_locals,
                                 {"x": i, "log": None, "y": [i]})
                self.assertIsNone(entry.tb_frame.f_back)
                self.assertIsNone(entry.tb_next)

    def test_what_the_body_held_is_released(self):
        class Held:
            pass

        def body(held):
            other = Held()
            refs.append(weakref.ref(other))
            held.x
            yield

        refs = []
        for i in range(ROUNDS):
            held = Held()
            refs.append(weakref.ref(held))
            try:
                for v in body(held):
                    pass
            except AttributeError:
                del held
            try:
                list(body(Held()))
            except AttributeError as e:
                self.assertIsNotNone(refs[-1]())
                error = e
            self.assertIsNotNone(refs[-1]())
            del error
        gc.collect()
        self.assertEqual([r for r in refs if r() is not None], [])

    def test_finalizers_run(self):
        class Final:
            def __del__(self):
                count[0] += 1

        def body():
            kept = Final()
            kept.missing
            yield

        count = [0]
        for i in range(1, ROUNDS):
            try:
                next(body())
            except AttributeError:
                pass
            self.assertEqual(count[0], i)

    def test_while_handling_another_error(self):
        def function(x):
            try:
                raise LookupError(x)
            except LookupError as first:
                try:
                    list(fails(x))
                except TypeError as second:
                    return first, second, sys.exception()

        for i in range(ROUNDS):
            first, second, handled = function(i)
            self.assertIs(second.__context__, first)
            self.assertIs(handled, second)

    def test_through_await_and_send(self):
        class Step:
            def __await__(self):
                yield 1
                raise ValueError(self)

        async def inner(x):
            await Step()

        async def quiet(x):
            try:
                await inner(x)
            except ValueError:
                return x

        async def loud(x):
            n = 0
            try:
                await inner(x)
            except KeyError:
                n = 1
            return n

        def collect(x):
            try:
                yield from fails_later(x)
            except ValueError as e:
                yield e.args[0]
            try:
                yield from fails(x)
            except TypeError:
                yield "end"

        for i in range(ROUNDS):
            self.assertEqual(list(collect(i)), [i, i + 1, i, "end"])
            coro = quiet(i)
            self.assertEqual(coro.send(None), 1)
            with self.assertRaises(StopIteration) as caught:
                coro.send(None)
            self.assertEqual(caught.exception.value, i)
            coro = loud(i)
            self.assertEqual(coro.send(None), 1)
            try:
                coro.send(None)
            except ValueError as e:
                error = e
            self.assertEqual(names(error),
                             ["test_through_await_and_send", "loud",
                              "inner", "__await__"])

    def test_observers_see_the_unwinding(self):
        def function():
            try:
                for v in fails(1):
                    pass
            except TypeError:
                return 1

        for i in range(ROUNDS):
            function()
        events = []

        def trace(frame, event, arg):
            if frame.f_code is fails.__code__:
                events.append((event, arg))
            return trace

        old = sys.gettrace()
        sys.settrace(trace)
        try:
            function()
        finally:
            sys.settrace(old)
        self.assertEqual([e for e, a in events if e != "line"],
                         ["call", "exception", "return"])
        self.assertEqual(function(), 1)


if __name__ == "__main__":
    unittest.main()
