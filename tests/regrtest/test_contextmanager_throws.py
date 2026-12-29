"""Exceptions through @contextmanager generators: what the generator does
with one decides whether the with statement goes on, raises it, or raises
another, with the tracebacks and contexts that go with each.
"""

import gc
import sys
import traceback
import unittest
import weakref
from contextlib import contextmanager

ROUNDS = 400


@contextmanager
def passes(log):
    log.append("in")
    try:
        yield log
    finally:
        log.append("out")


@contextmanager
def catches(*types):
    try:
        yield
    except types:
        pass


@contextmanager
def reraises():
    try:
        yield
    except Exception as e:
        raise e


@contextmanager
def replaces():
    try:
        yield
    except KeyError as e:
        raise ValueError("instead") from e


@contextmanager
def during():
    try:
        yield
    finally:
        raise ValueError("cleanup")


@contextmanager
def again():
    try:
        yield 1
    except KeyError:
        yield 2


@contextmanager
def bare():
    yield


class Throws(unittest.TestCase):
    def test_comes_out_again(self):
        for i in range(ROUNDS):
            log = []
            e = KeyError(i)
            try:
                with passes(log) as l:
                    self.assertIs(l, log)
                    raise e
            except KeyError as got:
                self.assertIs(got, e)
                self.assertIsNone(got.__context__)
                self.assertIsNone(got.__cause__)
                names = [f.name for f in traceback.extract_tb(got.__traceback__)]
                self.assertEqual(names, ["test_comes_out_again"])
            else:
                self.fail()
            self.assertEqual(log, ["in", "out"])

    def test_suppressed(self):
        n = 0
        for i in range(ROUNDS):
            with catches(KeyError, IndexError):
                raise (KeyError if i % 2 else IndexError)(i)
            n += 1
            self.assertEqual(sys.exc_info(), (None, None, None))
        self.assertEqual(n, ROUNDS)

    def test_raised_again_by_name(self):
        for i in range(ROUNDS):
            with self.assertRaises(KeyError) as cm:
                with reraises():
                    raise KeyError(i)
            self.assertEqual(cm.exception.args, (i,))
            self.assertIsNone(cm.exception.__context__)

    def test_replaced(self):
        for i in range(ROUNDS):
            try:
                with replaces():
                    raise KeyError(i)
            except ValueError as e:
                self.assertEqual(e.args, ("instead",))
                self.assertEqual(e.__cause__.args, (i,))
                self.assertIs(e.__context__, e.__cause__)
                names = [f.name for f in traceback.extract_tb(e.__traceback__)]
                self.assertEqual(names, ["test_replaced", "__exit__", "replaces"])
            else:
                self.fail()

    def test_an_error_in_the_cleanup(self):
        for i in range(ROUNDS):
            try:
                with during():
                    raise KeyError(i)
            except ValueError as e:
                self.assertEqual(e.args, ("cleanup",))
                self.assertEqual(e.__context__.args, (i,))
                self.assertIsNone(e.__cause__)
            else:
                self.fail()

    def test_yields_again(self):
        for i in range(ROUNDS):
            with self.assertRaisesRegex(RuntimeError, "didn't stop after throw"):
                with again():
                    raise KeyError(i)

    def test_stop_iteration(self):
        for i in range(ROUNDS):
            for cm in (bare(), reraises(), passes([])):
                e = StopIteration(i)
                try:
                    with cm:
                        raise e
                except StopIteration as got:
                    self.assertIs(got, e)
                    names = [f.name for f in traceback.extract_tb(got.__traceback__)]
                    self.assertEqual(names, ["test_stop_iteration"])
                else:
                    self.fail()
            with catches(StopIteration):
                raise StopIteration(i)

    def test_runtime_errors(self):
        for i in range(ROUNDS):
            e = RuntimeError(i)
            try:
                with bare():
                    raise e
            except RuntimeError as got:
                self.assertIs(got, e)
            else:
                self.fail()

        @contextmanager
        def other():
            try:
                yield
            except StopIteration as e:
                raise RuntimeError("other")

        for i in range(ROUNDS):
            with self.assertRaisesRegex(RuntimeError, "other") as cm:
                with other():
                    raise StopIteration(i)
            self.assertIsNone(cm.exception.__cause__)

    def test_not_an_exception(self):
        for kind in (KeyboardInterrupt, SystemExit, GeneratorExit):
            for i in range(50):
                log = []
                with self.assertRaises(kind):
                    with passes(log):
                        raise kind(i)
                self.assertEqual(log, ["in", "out"])

    def test_called_by_hand(self):
        cm = catches(KeyError)
        cm.__enter__()
        self.assertIs(cm.__exit__(KeyError, None, None), True)
        cm = catches(KeyError)
        cm.__enter__()
        e = IndexError("x")
        self.assertIs(cm.__exit__(IndexError, e, None), False)
        self.assertIsNone(e.__traceback__)
        cm = bare()
        cm.__enter__()
        with self.assertRaises(TypeError):
            cm.__exit__(int, 5, None)

    def test_a_generator_of_ones_own(self):
        class Gen:
            def __init__(self, act):
                self.act = act

            def __next__(self):
                return "item"

            def throw(self, value):
                return self.act(value)

            def close(self):
                self.closed = True

        def stop(value):
            raise StopIteration

        def same(value):
            raise value

        def other(value):
            raise OSError("other")

        @contextmanager
        def make(act):
            return Gen(act)

        for i in range(ROUNDS):
            with make(stop) as x:
                self.assertEqual(x, "item")
                raise KeyError(i)
            with self.assertRaises(KeyError):
                with make(same):
                    raise KeyError(i)
            with self.assertRaises(OSError):
                with make(other):
                    raise KeyError(i)
            cm = make(lambda value: None)
            with self.assertRaisesRegex(RuntimeError, "didn't stop"):
                with cm:
                    raise KeyError(i)
            self.assertTrue(cm.gen.closed)

    def test_nested(self):
        def f(i):
            log = []
            with catches(KeyError):
                with passes(log):
                    with reraises():
                        if i % 3 == 0:
                            raise KeyError(i)
                        if i % 3 == 1:
                            return log
                    log.append("end")
            log.append("after")
            return log

        want = [["in", "out", "after"], ["in", "out"], ["in", "end", "out", "after"]]
        for i in range(ROUNDS * 3):
            self.assertEqual(f(i), want[i % 3])

    def test_frames_seen_from_the_cleanup(self):
        seen = []

        @contextmanager
        def look():
            try:
                yield
            except KeyError:
                f = sys._getframe()
                seen.append((f.f_code.co_name, f.f_back.f_code.co_name,
                             f.f_back.f_back.f_code.co_name, sys.exception().args))

        for i in range(ROUNDS):
            with look():
                raise KeyError(i)
            self.assertEqual(seen.pop(), ("look", "__exit__",
                                          "test_frames_seen_from_the_cleanup", (i,)))

    def test_nothing_is_kept(self):
        class E(Exception):
            pass

        refs = []
        for i in range(ROUNDS):
            try:
                with passes([]):
                    e = E(i)
                    refs.append(weakref.ref(e))
                    raise e
            except E:
                pass
            del e
            with catches(E):
                e = E(i)
                refs.append(weakref.ref(e))
                raise e
            del e
        gc.collect()
        self.assertEqual([r for r in refs if r() is not None], [])


if __name__ == "__main__":
    unittest.main()
