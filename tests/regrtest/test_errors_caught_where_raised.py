"""Instructions that raise time after time where a handler catches them.

Compiled code runs such an instruction in place, and then the handler: what
the handler sees, and what the function does next, must be what they'd be
anywhere else.
"""

import gc
import sys
import unittest

ROUNDS = 600
missing = object()


class Released:
    count = 0

    def __del__(self):
        Released.count += 1


class Sometimes:
    """Takes the operations that plain values refuse."""

    def __call__(self):
        return "called"

    def __neg__(self):
        return "negative"

    def __lt__(self, other):
        return "less"

    def __gt__(self, other):
        return "greater"

    def __enter__(self):
        return "entered"

    def __exit__(self, *details):
        return False

    def __iter__(self):
        return iter((1, 2))

    def __floordiv__(self, other):
        return "divided"


def call(x):
    return x()


def negate(x):
    return -x


def compare(x):
    return x < "a"


def divide(x):
    return x // 0


def iterate(x):
    return [y for y in x]


def loop(x):
    total = 0
    for y in x:
        total += y
    return total


def enter(x):
    with x as y:
        return y


def unpack(x):
    a, b = x
    return a, b


def name(x):
    return not_defined_anywhere


def unbound(x):
    if x is missing:
        value = 1
    return value


def unhashable(x):
    return {x: 1}


CASES = [
    (call, 3, TypeError, "'int' object is not callable", "called"),
    (call, None, TypeError, "'NoneType' object is not callable", "called"),
    (negate, "s", TypeError, "bad operand type for unary -: 'str'",
     "negative"),
    (compare, 1, TypeError,
     "'<' not supported between instances of 'int' and 'str'", "less"),
    (divide, 1, ZeroDivisionError, None, "divided"),
    (iterate, 1, TypeError, "'int' object is not iterable", [1, 2]),
    (loop, None, TypeError, "'NoneType' object is not iterable", 3),
    (enter, 1, TypeError, None, "entered"),
    (unpack, 1, TypeError, "cannot unpack non-iterable int object", (1, 2)),
    (name, 1, NameError, "name 'not_defined_anywhere' is not defined", None),
    (unbound, 1, UnboundLocalError, None, None),
    (unhashable, [], TypeError, None, None),
]


def caught(function, value):
    try:
        return function(value)
    except Exception as error:
        return error


class RaiseTests(unittest.TestCase):
    def test_raised_in_the_function_called(self):
        for function, bad, kind, message, good in CASES:
            with self.subTest(function=function.__name__, value=bad):
                lines = set()
                for _ in range(ROUNDS):
                    error = caught(function, bad)
                    self.assertIs(type(error), kind)
                    if message is not None:
                        self.assertEqual(str(error), message)
                    last = error.__traceback__.tb_next
                    self.assertIs(last.tb_frame.f_code, function.__code__)
                    lines.add(last.tb_lineno)
                self.assertEqual(len(lines), 1)
                self.assertIsNone(error.__context__)
                # The same instruction does its work for another operand.
                if good is not None:
                    for _ in range(ROUNDS):
                        self.assertEqual(function(Sometimes()), good)
                    self.assertIs(type(caught(function, bad)), kind)

    def test_raised_under_the_handler(self):
        def check(x, kept):
            seen = []
            for value in (x, Sometimes(), x):
                held = [kept, value]
                try:
                    seen.append(1 if held else 2)
                    seen.append((value(), -value, value < "a", value // 0))
                except TypeError as error:
                    seen.append(str(error))
                    self.assertIs(sys.exception(), error)
                self.assertIsNone(sys.exception())
                seen.append(held[0])
            return seen

        expected = [
            1, "'int' object is not callable", 5,
            1, ("called", "negative", "less", "divided"), 5,
            1, "'int' object is not callable", 5,
        ]
        for _ in range(ROUNDS):
            self.assertEqual(check(1, 5), expected)

    def test_operands_are_released(self):
        def function(x):
            try:
                return [Released(), 1, x()]
            except TypeError:
                return Released.count

        Released.count = 0
        for i in range(ROUNDS):
            function(None)
        gc.collect()
        self.assertEqual(Released.count, ROUNDS)

    def test_handler_that_looks_at_the_frame(self):
        def function(x, y):
            z = x + 1
            try:
                z = y()
            except TypeError:
                return sys._getframe().f_lineno - first, dict(locals())

        first = function.__code__.co_firstlineno
        for i in range(ROUNDS):
            line, names = function(i, None)
            self.assertEqual(line, 5)
            self.assertEqual(names, {"x": i, "y": None, "z": i + 1,
                                     "first": first})

    def test_raised_and_raised_again(self):
        def inner(x):
            try:
                return -x
            except TypeError as error:
                raise ValueError("again") from error

        def outer(x):
            try:
                inner(x)
            except ValueError as error:
                return error

        for _ in range(ROUNDS):
            error = outer("s")
            self.assertIs(type(error.__cause__), TypeError)
            self.assertIs(error.__cause__, error.__context__)

    def test_finally_and_loops(self):
        def function(values):
            out = []
            for value in values:
                try:
                    try:
                        out.append(value())
                    finally:
                        out.append("f")
                except TypeError:
                    out.append("e")
                    continue
                out.append("n")
            return out

        for _ in range(ROUNDS):
            self.assertEqual(
                function((1, Sometimes(), None, "s", Sometimes())),
                ["f", "e", "called", "f", "n", "f", "e", "f", "e",
                 "called", "f", "n"])

    def test_generators(self):
        def numbers(values):
            for value in values:
                try:
                    yield -value
                except TypeError:
                    yield None

        for _ in range(ROUNDS):
            self.assertEqual(list(numbers((1, "a", 2, None))),
                             [-1, None, -2, None])

    def test_tracing_sees_the_exception(self):
        def function(x):
            try:
                return x()
            except TypeError:
                return 0

        for _ in range(ROUNDS):
            function(1)
        events = []

        def trace(frame, event, arg):
            if frame.f_code is function.__code__:
                events.append(event)
                return trace

        old = sys.gettrace()
        sys.settrace(trace)
        try:
            function(1)
        finally:
            sys.settrace(old)
        self.assertEqual(events.count("exception"), 1)
        self.assertEqual(function(1), 0)


if __name__ == "__main__":
    unittest.main()
