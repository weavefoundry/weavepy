"""`iter(callable, sentinel)`: the `callable_iterator` type, its steps
(CPython's `calliter_iternext`: `sentinel == result` with identity first,
a `StopIteration` from the callable ending it, a re-entrant step that
ends it), its `__reduce__`, and its use in hot loops."""

import collections.abc
import copy
import functools
import io
import unittest


class CallableIteratorType(unittest.TestCase):
    def test_type(self):
        it = iter(lambda: 1, 0)
        self.assertEqual(type(it).__name__, "callable_iterator")
        self.assertEqual(type(it).__module__, "builtins")
        self.assertIs(iter(it), it)
        self.assertIsInstance(it, collections.abc.Iterator)
        with self.assertRaises(TypeError):
            type(it)(lambda: 1, 0)
        with self.assertRaises(TypeError):
            iter(42, 42)

    def test_basic_and_exhaustion(self):
        src = [5, 4, 3, 0, 9]
        calls = []

        def f():
            calls.append(1)
            return src.pop(0)

        it = iter(f, 0)
        self.assertEqual(list(it), [5, 4, 3])
        self.assertEqual(len(calls), 4)
        # Spent: the callable isn't called again.
        self.assertRaises(StopIteration, next, it)
        self.assertEqual(len(calls), 4)

    def test_sentinel_compares_first(self):
        order = []

        class R:
            def __eq__(self, o):
                order.append("R")
                return False

        class S:
            def __eq__(self, o):
                order.append("S")
                return False

        vals = iter([R(), R()])
        out = []
        for x in iter(lambda: next(vals, None), S()):
            if x is None:
                break
            out.append(x)
        self.assertEqual(len(out), 2)
        self.assertEqual(order, ["S", "S", "S"])

    def test_identity_before_eq(self):
        nan = float("nan")
        vals = iter([1.0, 2.0, nan, 3.0])
        self.assertEqual(list(iter(lambda: next(vals), nan)), [1.0, 2.0])

    def test_stop_iteration_from_callable(self):
        vals = iter([1, 2])
        calls = []

        def f():
            calls.append(1)
            return next(vals)

        it = iter(f, object())
        self.assertEqual(list(it), [1, 2])
        self.assertEqual(len(calls), 3)
        self.assertRaises(StopIteration, next, it)
        self.assertEqual(len(calls), 3)

    def test_error_mid_stream_keeps_going(self):
        n = [0]

        def f():
            n[0] += 1
            if n[0] == 2:
                raise ValueError("boom")
            return n[0]

        it = iter(f, 4)
        self.assertEqual(next(it), 1)
        self.assertRaises(ValueError, next, it)
        self.assertEqual(list(it), [3])

    def test_eq_raises(self):
        class Bad:
            def __eq__(self, o):
                raise KeyError("eq")

        it = iter(lambda: 1, Bad())
        self.assertRaises(KeyError, next, it)

    def test_reentrant_exhaustion(self):
        # gh-101892: a step whose call exhausted the iterator ends too.
        state = {"n": 0}

        def f():
            state["n"] += 1
            if state["n"] == 1:
                self.assertEqual(list(it), [])
                return 7
            return 0

        it = iter(f, 0)
        self.assertEqual(list(it), [])

    def test_reduce_and_copy(self):
        src = [1, 2, 0]
        it = iter(src.pop, 1)
        r = it.__reduce__()
        self.assertIs(r[0], iter)
        self.assertEqual(r[1][1], 1)
        c = copy.copy(it)
        self.assertEqual(type(c).__name__, "callable_iterator")
        self.assertEqual(list(c), [0, 2])
        spent = iter([1, 0].pop, 1)
        self.assertEqual(list(spent), [0])
        self.assertEqual(spent.__reduce__(), (iter, ((),)))

    def test_read_chunks(self):
        f = io.BytesIO(b"abcdefghij")
        chunks = list(iter(functools.partial(f.read, 4), b""))
        self.assertEqual(chunks, [b"abcd", b"efgh", b"ij"])

    def test_hot_loops(self):
        def g():
            return 1

        total = 0
        for _ in range(400):
            src = [3, 2, 1, 0]
            total += sum(iter(src.pop, 3))
            c = 0
            for x in iter(g, 0):
                c += x
                if c == 3:
                    break
            total += c
            it = iter([1, 2, 0, 3]).__next__
            total += sum(x for x in iter(it, 0))
        self.assertEqual(total, 400 * (3 + 3 + 3))


if __name__ == "__main__":
    unittest.main()
