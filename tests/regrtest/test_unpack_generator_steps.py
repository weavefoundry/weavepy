"""Unpacking a generator in a hot loop: the right items, the generator
left as CPython leaves it, and CPython's errors for wrong lengths."""

import unittest

N = 3000


def two(a, b):
    yield a
    yield b


def three_then_call(a):
    yield a
    yield len([a])
    yield str(a)


def short(a):
    yield a


def long(a):
    yield a
    yield a + 1
    yield a + 2


def raising(a):
    yield a
    raise KeyError(a)


def returning(a):
    yield a
    yield a * 2
    return "done"


class Tracked:
    log = []

    def __init__(self, v):
        self.v = v

    def __del__(self):
        Tracked.log.append(self.v)


def holding(a):
    t = Tracked(a)
    yield t.v
    yield a + 1


class Pair:
    def __init__(self, x, y):
        self.x = x
        self.y = y

    def __iter__(self):
        yield self.x
        yield self.y


class UnpackGeneratorTest(unittest.TestCase):
    def test_pairs(self):
        total = 0
        for i in range(N):
            a, b = two(i, "x")
            total += a
            self.assertEqual(b, "x")
        self.assertEqual(total, sum(range(N)))

    def test_local_generator(self):
        out = []
        for i in range(N):
            g = two(i, i + 1)
            a, b = g
            out.append(a + b)
            self.assertRaises(StopIteration, next, g)
        self.assertEqual(out, [2 * i + 1 for i in range(N)])

    def test_body_with_call(self):
        out = []
        for i in range(N):
            a, b, c = three_then_call(i)
            out.append((a, b, c))
        self.assertEqual(out, [(i, 1, str(i)) for i in range(N)])

    def test_too_few(self):
        for i in range(N):
            with self.assertRaises(ValueError) as cm:
                a, b = short(i)
            self.assertEqual(str(cm.exception),
                             "not enough values to unpack (expected 2, got 1)")

    def test_too_many(self):
        for i in range(N):
            g = long(i)
            with self.assertRaises(ValueError) as cm:
                a, b = g
            self.assertEqual(str(cm.exception),
                             "too many values to unpack (expected 2)")
            # CPython stops at the first surplus item.
            self.assertEqual(next(g, None), None)

    def test_too_many_keeps_rest(self):
        def four(a):
            yield a
            yield a
            yield a
            yield "last"
        for i in range(N):
            g = four(i)
            with self.assertRaises(ValueError):
                a, b = g
            self.assertEqual(next(g), "last")

    def test_raise_inside(self):
        for i in range(N):
            with self.assertRaises(KeyError) as cm:
                a, b = raising(i)
            self.assertEqual(cm.exception.args, (i,))

    def test_returning(self):
        for i in range(N):
            a, b = returning(i)
            self.assertEqual((a, b), (i, 2 * i))

    def test_finalizer(self):
        Tracked.log.clear()
        for i in range(N):
            a, b = holding(i)
            self.assertEqual((a, b), (i, i + 1))
            self.assertEqual(Tracked.log[-1], i)
        self.assertEqual(len(Tracked.log), N)

    def test_iter_generator(self):
        p = Pair(1, "y")
        for i in range(N):
            p.x = i
            a, b = p
            self.assertEqual((a, b), (i, "y"))

    def test_iter_generator_errors(self):
        class Three:
            def __iter__(self):
                yield 1
                yield 2
                yield 3

        class Calls:
            def __init__(self, v):
                self.v = v

            def __iter__(self):
                yield self.v
                yield abs(-self.v)

        class Counted:
            calls = 0

            def __iter__(self):
                Counted.calls += 1
                yield "a"
                yield "b"

        t, c, k = Three(), Calls(0), Counted()
        for i in range(N):
            with self.assertRaises(ValueError) as cm:
                a, b = t
            self.assertEqual(str(cm.exception),
                             "too many values to unpack (expected 2)")
            c.v = i
            a, b = c
            self.assertEqual((a, b), (i, i))
            a, b = Calls(i)
            self.assertEqual((a, b), (i, i))
            a, b = k
            self.assertEqual(a + b, "ab")
        self.assertEqual(Counted.calls, N)

    def test_starred(self):
        for i in range(N):
            a, *rest = long(i)
            self.assertEqual((a, rest), (i, [i + 1, i + 2]))

    def test_nested_generators(self):
        def outer(n):
            for x in two(n, n + 1):
                yield x
        out = []
        for i in range(N):
            a, b = outer(i)
            out.append(b - a)
        self.assertEqual(out, [1] * N)


if __name__ == "__main__":
    unittest.main()
