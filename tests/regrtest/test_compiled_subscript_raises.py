"""Subscript misses raised from compiled code with values pending below.

A dict's missing key or a sequence's index out of range raised while other
values wait on the stack (`t += d[k]`, `f(x, d[k])`, `[a, d[k]]`) is
raised in compiled code: the pending values are written out on the miss
path only. The handler must see the usual exception (class, args,
traceback line), the pending values must be released exactly once, and a
raise with no handler must reach the caller. A leaf `__exit__` that
suppresses (`contextlib.suppress`) must keep its meaning once compiled code
calls it directly.
"""

import contextlib
import unittest
import weakref

N = 20000


class Box:
    def __init__(self, v):
        self.v = v


def augmented(d, n):
    t = 0
    missed = 0
    for i in range(n):
        try:
            t += d[i]
        except KeyError:
            missed += 1
    return t, missed


def as_argument(d, n):
    out = []
    missed = 0
    for i in range(n):
        try:
            out.append((i, d[i]))
        except KeyError as e:
            missed += 1
            last = e
    return len(out), missed, last.args


def in_display(xs, n):
    missed = 0
    k = 0
    for i in range(n):
        try:
            k += len([i, xs[i], i])
        except IndexError:
            missed += 1
    return k, missed


def in_string(s, n):
    missed = 0
    for i in range(n):
        try:
            c = "" + s[i]
        except IndexError as e:
            missed += 1
            msg = str(e)
    return missed, msg


def line_of_raise(d, n):
    lines = set()
    for i in range(n):
        try:
            x = 1 + d[i]  # the raising line
        except KeyError as e:
            tb = e.__traceback__
            lines.add(tb.tb_lineno - tb.tb_frame.f_code.co_firstlineno)
    return lines


def never_added(d, n):
    # The addition never runs: its result's local has no type evidence.
    missed = 0
    for i in range(n):
        try:
            x = 1 + d[i]
        except KeyError:
            missed += 1
    return missed


def unhandled(d, i):
    return 1 + d[i]


def pending_objects(d, n):
    # The pending value below the subscript is an object: released once.
    refs = []
    for i in range(n):
        b = Box(i)
        refs.append(weakref.ref(b))
        try:
            pair = (b, d[i])
        except KeyError:
            pass
        del b
    return sum(r() is not None for r in refs)


class Leaf:
    def __init__(self, *exc):
        self.exc = exc

    def __enter__(self):
        return self

    def __exit__(self, t, v, tb):
        return t is not None and issubclass(t, self.exc)


def suppressing(n, cm_factory):
    d = {}
    hit = 0
    for i in range(n):
        with cm_factory(KeyError):
            hit += d[i]
        hit += 1
    return hit


def propagating(n):
    d = {}
    caught = 0
    for i in range(n):
        try:
            with Leaf(IndexError):
                hit = d[i]
        except KeyError as e:
            caught += e.args == (i,)
    return caught


class SubscriptRaiseTests(unittest.TestCase):
    def test_augmented(self):
        d = {i: i for i in range(0, N, 3)}
        self.assertEqual(augmented(d, N), (sum(d.values()), N - len(d)))

    def test_as_argument(self):
        d = {i: i for i in range(0, N, 2)}
        self.assertEqual(as_argument(d, N), (len(d), N - len(d), (N - 1,)))

    def test_index_errors(self):
        xs = list(range(N // 2))
        self.assertEqual(in_display(xs, N), (3 * (N // 2), N - N // 2))
        self.assertEqual(in_display(tuple(xs), N), (3 * (N // 2), N - N // 2))
        self.assertEqual(in_string("abc", N), (N - 3, "string index out of range"))

    def test_traceback_line(self):
        self.assertEqual(line_of_raise({}, N), {4})

    def test_store_never_reached(self):
        self.assertEqual(never_added({}, N), N)

    def test_unhandled(self):
        d = {}
        for i in range(N):
            with self.assertRaises(KeyError) as cm:
                unhandled(d, i)
            self.assertEqual(cm.exception.args, (i,))

    def test_pending_objects_released(self):
        self.assertEqual(pending_objects({}, N), 0)

    def test_suppress(self):
        self.assertEqual(suppressing(N, contextlib.suppress), N)
        self.assertEqual(suppressing(N, Leaf), N)

    def test_exit_returning_false_propagates(self):
        self.assertEqual(propagating(N), N)


if __name__ == "__main__":
    unittest.main()
