"""Exception classes with a Python `__init__`, built from compiled code.

Warm callers allocate the exception with its `args` seeded from the call,
as `BaseException.__new__` seeds them, and enter `__init__` directly; a
`super().__init__(...)` that reaches `BaseException.__init__` stores the
new `args` in place. `args`, `str()`, a `StopIteration`'s `value`,
attributes, tracebacks and errors must all keep CPython's behavior.
"""

import unittest


class AppError(Exception):
    def __init__(self, msg, code):
        super().__init__(msg)
        self.code = code


class NoSuper(Exception):
    def __init__(self, a, b=2):
        self.total = a + b


class Rewrites(ValueError):
    def __init__(self, *parts):
        super().__init__("-".join(parts), len(parts))


class Stop(StopIteration):
    def __init__(self, v):
        super().__init__(v * 2)


class Fails(Exception):
    def __init__(self, v):
        if v < 0:
            raise TypeError("negative")
        super().__init__(v)


class ExceptionInitEntryTests(unittest.TestCase):
    def test_super_init(self):
        for i in range(3000):
            e = AppError("boom", i)
            self.assertEqual((e.args, e.code, str(e)), (("boom",), i, "boom"))
            self.assertIsNone(e.__traceback__)

    def test_args_seeded_without_super(self):
        for i in range(3000):
            e = NoSuper(i)
            self.assertEqual((e.args, e.total), ((i,), i + 2))
            e = NoSuper(i, 5)
            self.assertEqual((e.args, e.total), ((i, 5), i + 5))

    def test_rewritten_args(self):
        for i in range(3000):
            e = Rewrites("a", str(i))
            self.assertEqual(e.args, ("a-%d" % i, 2))
            self.assertIsInstance(e, ValueError)

    def test_stop_iteration_value(self):
        for i in range(3000):
            e = Stop(i)
            self.assertEqual((e.value, e.args), (2 * i, (2 * i,)))

    def test_raise_and_catch(self):
        caught = 0
        for i in range(3000):
            try:
                raise AppError("x", i)
            except AppError as e:
                caught += e.code == i
                self.assertEqual(e.__traceback__.tb_frame.f_code.co_name, "test_raise_and_catch")
        self.assertEqual(caught, 3000)

    def test_errors(self):
        for i in range(3000):
            self.assertEqual(Fails(i).args, (i,))
        with self.assertRaisesRegex(TypeError, "negative"):
            Fails(-1)
        with self.assertRaises(TypeError):
            AppError("only one")
        with self.assertRaises(TypeError):
            NoSuper()

    def test_heap_arguments(self):
        for i in range(3000):
            payload = [i]
            e = AppError(payload, None)
            self.assertIs(e.args[0], payload)


if __name__ == "__main__":
    unittest.main()
