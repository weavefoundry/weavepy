"""A bare `raise` in hot code: the handled exception goes on with the
traceback it has and its chaining untouched, through nested handlers,
helpers called from a handler, generators suspended in one, `finally`
blocks, and with nothing being handled."""

import sys
import traceback
import unittest

N = 400
D = {}


def tb_lines(e):
    return [f.name for f in traceback.extract_tb(e.__traceback__)]


def inner():
    return D[1]


def reraises():
    try:
        inner()
    except KeyError:
        raise


def helper_reraise():
    raise


def via_helper():
    try:
        D[2]
    except KeyError:
        helper_reraise()


class BareRaiseTest(unittest.TestCase):
    def test_same_object_and_traceback(self):
        for i in range(N):
            try:
                reraises()
            except KeyError as e:
                self.assertEqual(e.args, (1,))
                self.assertEqual(tb_lines(e), ["test_same_object_and_traceback", "reraises", "inner"])
                self.assertIsNone(e.__context__)

    def test_in_loop_same_frame(self):
        caught = 0
        for i in range(N):
            try:
                try:
                    D[i]
                except KeyError:
                    raise
            except KeyError as e:
                caught += 1
                self.assertEqual(e.args, (i,))
                self.assertEqual(len(tb_lines(e)), 1)
        self.assertEqual(caught, N)

    def test_context_kept(self):
        for i in range(N):
            try:
                try:
                    try:
                        raise ValueError(i)
                    except ValueError:
                        raise KeyError(i)
                except KeyError as k:
                    k.__context__ = None if i % 2 else k.__context__
                    raise
            except KeyError as e:
                if i % 2:
                    self.assertIsNone(e.__context__)
                else:
                    self.assertIsInstance(e.__context__, ValueError)

    def test_nested_handlers_raise_innermost(self):
        for i in range(N):
            try:
                try:
                    raise ValueError("outer")
                except ValueError:
                    try:
                        raise KeyError("inner")
                    except KeyError:
                        pass
                    raise
            except ValueError as e:
                self.assertEqual(e.args, ("outer",))
            else:
                self.fail("no raise")

    def test_helper_reraises_callers_exception(self):
        for i in range(N):
            try:
                via_helper()
            except KeyError as e:
                self.assertEqual(e.args, (2,))
                self.assertEqual(tb_lines(e)[-1], "via_helper")

    def test_no_active_exception(self):
        for i in range(N // 4):
            with self.assertRaises(RuntimeError) as cm:
                helper_reraise()
            self.assertIn("No active exception", str(cm.exception))

    def test_finally_and_counts(self):
        log = []
        for i in range(N):
            try:
                try:
                    if i % 3 == 0:
                        raise IndexError(i)
                    log.append(i)
                except IndexError:
                    log.append(-i)
                    raise
                finally:
                    log.append("f")
            except IndexError:
                log.append("c")
        self.assertEqual(log.count("f"), N)
        self.assertEqual(log.count("c"), len(range(0, N, 3)))

    def test_generator_suspended_in_handler(self):
        def gen():
            try:
                raise ValueError("g")
            except ValueError:
                yield 1
                raise

        for i in range(N // 2):
            g = gen()
            self.assertEqual(next(g), 1)
            try:
                raise KeyError("caller")
            except KeyError:
                with self.assertRaises(ValueError) as cm:
                    next(g)
            self.assertEqual(cm.exception.args, ("g",))

    def test_exc_info_after(self):
        for i in range(N):
            try:
                try:
                    D[i]
                except KeyError:
                    raise
            except KeyError:
                pass
            self.assertIsNone(sys.exception())

    def test_finalizer_runs_after_catch(self):
        died = []

        class E(Exception):
            def __del__(self):
                died.append(1)

        for i in range(N // 4):
            try:
                try:
                    raise E()
                except E:
                    raise
            except E:
                pass
            self.assertEqual(len(died), i + 1)


if __name__ == "__main__":
    unittest.main()
