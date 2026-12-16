"""Generators whose bodies hold a `raise` (an argument check before the
loop, a check inside it) give the same items, exceptions, chaining,
tracebacks and closed state as CPython, before and after they run often
enough to compile, under each kind of consumer."""

import sys
import traceback
import unittest


def bits(num):
    original = num
    if isinstance(num, int) and num < 0:
        raise ValueError("%r is not a positive integer" % original)
    while num:
        b = num & (~num + 1)
        yield b
        num ^= b


def checked(xs, limit):
    for x in xs:
        if x > limit:
            raise OverflowError(f"{x} over {limit}")
        yield x * 2


def caused(xs):
    for x in xs:
        if x < 0:
            raise KeyError(x) from ValueError("negative")
        yield x


def in_handler(xs):
    for x in xs:
        try:
            v = 10 // x
        except ZeroDivisionError:
            raise LookupError("zero")
        yield v


def recovers(xs):
    for x in xs:
        try:
            if x % 3 == 0:
                raise RuntimeError(x)
            yield x
        except RuntimeError as e:
            yield -e.args[0]


class Custom(Exception):
    pass


def custom(xs):
    for x in xs:
        if x == 7:
            raise Custom(x)
        yield x


WARM = 600


class GeneratorRaises(unittest.TestCase):
    def test_prologue_check(self):
        for _ in range(WARM):
            self.assertEqual(list(bits(13)), [1, 4, 8])
        for consume in (list, tuple, sum, lambda g: [x for x in g], lambda g: next(g)):
            with self.assertRaises(ValueError) as cm:
                consume(bits(-3))
            self.assertEqual(str(cm.exception), "-3 is not a positive integer")
        self.assertEqual(list(bits(13)), [1, 4, 8])

    def test_raise_in_loop_after_items(self):
        for _ in range(WARM):
            self.assertEqual(list(checked(range(5), 10)), [0, 2, 4, 6, 8])
        got = []
        with self.assertRaises(OverflowError) as cm:
            for v in checked(range(20), 3):
                got.append(v)
        self.assertEqual(got, [0, 2, 4, 6])
        self.assertEqual(str(cm.exception), "4 over 3")
        g = checked(range(20), 1)
        self.assertEqual(next(g), 0)
        self.assertEqual(next(g), 2)
        with self.assertRaises(OverflowError):
            next(g)
        # A generator that raised is finished.
        with self.assertRaises(StopIteration):
            next(g)
        self.assertEqual(list(g), [])

    def test_traceback_names_the_raise(self):
        for _ in range(WARM):
            list(checked(range(3), 5))
        try:
            list(checked(range(9), 2))
        except OverflowError as e:
            frames = traceback.extract_tb(e.__traceback__)
        else:
            self.fail("no raise")
        self.assertEqual(frames[-1].name, "checked")
        self.assertIn("raise OverflowError", frames[-1].line)

    def test_cause_and_context(self):
        for _ in range(WARM):
            self.assertEqual(list(caused([1, 2])), [1, 2])
            self.assertEqual(list(in_handler([1, 2, 5])), [10, 5, 2])
        with self.assertRaises(KeyError) as cm:
            list(caused([3, -1, 4]))
        self.assertIsInstance(cm.exception.__cause__, ValueError)
        self.assertTrue(cm.exception.__suppress_context__)
        with self.assertRaises(LookupError) as cm:
            list(in_handler([2, 0, 1]))
        self.assertIsInstance(cm.exception.__context__, ZeroDivisionError)
        self.assertIsNone(cm.exception.__cause__)
        self.assertIsNone(sys.exc_info()[1])

    def test_caught_in_body(self):
        want = [-0, 1, 2, -3, 4, 5, -6, 7]
        for _ in range(WARM):
            self.assertEqual(list(recovers(range(8))), want)
        out = []
        for v in recovers(range(8)):
            out.append(v)
        self.assertEqual(out, want)
        self.assertIsNone(sys.exc_info()[1])

    def test_raising_often_then_not(self):
        for i in range(WARM):
            if i % 2:
                with self.assertRaises(Custom) as cm:
                    list(custom(range(10)))
                self.assertEqual(cm.exception.args, (7,))
            else:
                self.assertEqual(list(custom(range(5))), [0, 1, 2, 3, 4])
        for _ in range(200):
            with self.assertRaises(Custom):
                sum(custom(range(10)))
        self.assertEqual(sum(custom(range(7))), 21)
        self.assertEqual([x for x in custom(range(3))], [0, 1, 2])


if __name__ == "__main__":
    unittest.main()
