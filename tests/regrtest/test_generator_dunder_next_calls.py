"""Calls of a generator's `__next__` method, loaded or bound.

`gen.__next__()` in a loop loads the method without making a bound
method, and its call (or a bound `nxt = gen.__next__; nxt()`) steps the
generator as `next(gen)` does. Results, exhaustion, exceptions raised
in the body, re-entry, closing and the argument check must all match the
ordinary paths.
"""

import sys
import unittest

ROUNDS = 300


def counter(n):
    for i in range(n):
        yield i * 2


def helper(x):
    return x + 100


def calling(n):
    for i in range(n):
        yield helper(i)


def returns_value():
    yield 1
    return "done"


class Boom(Exception):
    pass


def raises_at(k):
    for i in range(5):
        if i == k:
            raise Boom(i)
        yield i


class DunderNextTests(unittest.TestCase):

    def test_method_form_loop(self):
        for _ in range(ROUNDS):
            g = counter(6)
            got = [g.__next__() for _ in range(6)]
            self.assertEqual(got, [0, 2, 4, 6, 8, 10])
            with self.assertRaises(StopIteration):
                g.__next__()
            with self.assertRaises(StopIteration):
                g.__next__()

    def test_bound_form_loop(self):
        for _ in range(ROUNDS):
            g = counter(4)
            nxt = g.__next__
            got = []
            while True:
                try:
                    got.append(nxt())
                except StopIteration:
                    break
            self.assertEqual(got, [0, 2, 4, 6])
            self.assertEqual(nxt.__name__, "__next__")
            self.assertIs(nxt.__self__, g)

    def test_body_that_calls(self):
        for _ in range(ROUNDS):
            g = calling(5)
            self.assertEqual([g.__next__() for _ in range(5)],
                             [100, 101, 102, 103, 104])
            with self.assertRaises(StopIteration):
                g.__next__()

    def test_generator_expression(self):
        for _ in range(ROUNDS):
            g = (x * x for x in range(4))
            self.assertEqual(g.__next__(), 0)
            self.assertEqual(g.__next__(), 1)
            self.assertEqual(list(g), [4, 9])

    def test_return_value(self):
        for _ in range(ROUNDS):
            g = returns_value()
            self.assertEqual(g.__next__(), 1)
            with self.assertRaises(StopIteration) as cm:
                g.__next__()
            self.assertEqual(cm.exception.value, "done")

    def test_raise_from_body(self):
        for k in range(5):
            for _ in range(ROUNDS // 5):
                g = raises_at(k)
                got = []
                with self.assertRaises(Boom) as cm:
                    while True:
                        got.append(g.__next__())
                self.assertEqual(got, list(range(k)))
                self.assertEqual(cm.exception.args, (k,))
                with self.assertRaises(StopIteration):
                    g.__next__()

    def test_mixed_with_next_and_send(self):
        for _ in range(ROUNDS):
            g = counter(6)
            self.assertEqual(next(g), 0)
            self.assertEqual(g.__next__(), 2)
            self.assertEqual(g.send(None), 4)
            nxt = g.__next__
            self.assertEqual(nxt(), 6)
            self.assertEqual(type(g).__next__(g), 8)
            self.assertEqual(g.__next__(), 10)

    def test_close_then_next(self):
        for _ in range(ROUNDS):
            g = counter(10)
            self.assertEqual(g.__next__(), 0)
            g.close()
            with self.assertRaises(StopIteration):
                g.__next__()

    def test_reentry(self):
        def selfish():
            yield me.__next__()
        for _ in range(50):
            me = selfish()
            with self.assertRaises(ValueError):
                me.__next__()

    def test_running_flag_and_frame(self):
        def watcher():
            yield sys._getframe(1).f_code.co_name
            yield w.gi_running
        for _ in range(50):
            w = watcher()
            self.assertEqual(w.__next__(), "test_running_flag_and_frame")
            self.assertTrue(w.__next__())

    def test_argument_check(self):
        g = counter(3)
        with self.assertRaises(TypeError):
            g.__next__(1)
        with self.assertRaises(TypeError):
            type(g).__next__(g, 1)
        nxt = g.__next__
        with self.assertRaises(TypeError):
            nxt(1)
        # (A refused call doesn't step it.)
        self.assertEqual(g.__next__(), 0)

    def test_finally_runs(self):
        log = []

        def guarded():
            try:
                yield 1
                yield 2
            finally:
                log.append("f")
        for _ in range(ROUNDS):
            g = guarded()
            self.assertEqual(g.__next__(), 1)
            del g
        self.assertEqual(log, ["f"] * ROUNDS)

    def test_traceback_through_next(self):
        def bad():
            yield 1
            1 / 0
        for _ in range(50):
            g = bad()
            g.__next__()
            try:
                g.__next__()
            except ZeroDivisionError as e:
                names = []
                tb = e.__traceback__
                while tb is not None:
                    names.append(tb.tb_frame.f_code.co_name)
                    tb = tb.tb_next
                self.assertEqual(names, ["test_traceback_through_next", "bad"])
            else:
                self.fail("no error")


if __name__ == "__main__":
    unittest.main()
