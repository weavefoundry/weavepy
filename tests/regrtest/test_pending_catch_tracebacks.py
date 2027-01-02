"""Exceptions caught in warm compiled callees: traceback entries, frame
objects and locals seen through them while the handler runs and after
the callee returns, sys.exception() in a handler's callee, a new
exception or a bare raise leaving a handler, sys._getframe() in a
handler's callee, with-statement exits keeping the traceback, frame
clear(), finalizer timing; and int(text) of strings that parse or
don't, in place."""

import contextlib
import sys
import traceback
import unittest


class Lazy:
    def __init__(self, n):
        self.n = n

    @property
    def tail(self):
        try:
            return self._tail
        except AttributeError:
            self._tail = self.n * 2
            return self._tail


def miss_fill(n):
    return Lazy(n).tail


saved = []


def keep_as(i):
    local_marker = i * 3
    try:
        {}[i]
    except KeyError as e:
        saved.append(e)
    return local_marker


def reader():
    return sys.exception()


def keep_via_callee(i):
    tag = "k%d" % i
    try:
        raise ValueError(tag)
    except ValueError:
        saved.append(reader())
    return tag


def fmt_in_callee():
    return traceback.format_exc()


def handler_formats(i):
    v = i
    try:
        [][v]
    except IndexError:
        return fmt_in_callee()


def new_in_handler(i):
    try:
        raise KeyError(i)
    except KeyError:
        raise RuntimeError("inner %d" % i)


def bare_reraise(i):
    try:
        int("x%d" % i)
    except ValueError:
        raise


def names():
    f = sys._getframe(1)
    r = []
    while f is not None and len(r) < 2:
        r.append(f.f_code.co_name)
        f = f.f_back
    return r


def getframe_in_handler(i):
    try:
        raise TypeError
    except TypeError:
        return names()


def nested(i):
    try:
        raise ValueError("a")
    except ValueError:
        try:
            raise KeyError("b")
        except KeyError:
            return sys.exception().__context__.args


def own_exc_info(i):
    try:
        1 / 0
    except ZeroDivisionError:
        return sys.exc_info()


class CM:
    def __enter__(self):
        return self

    def __exit__(self, t, v, tb):
        self.tb = tb
        return True


def with_exit(i):
    cm = CM()
    q = i + 100
    with cm:
        raise OSError(i)
    return cm.tb


log = []


class Dies:
    def __init__(self, i):
        self.i = i

    def __del__(self):
        log.append(self.i)


def finalizer_timing(i):
    d = Dies(i)
    try:
        raise LookupError
    except LookupError:
        pass
    return i


def suppressed(d):
    with contextlib.suppress(KeyError):
        return d["a"]
    return None


def parse(s):
    try:
        return int(s)
    except ValueError as e:
        return str(e)


def rel(tb):
    return tb.tb_lineno - tb.tb_frame.f_code.co_firstlineno


class PendingCatchTest(unittest.TestCase):
    def test_miss_then_fill(self):
        for i in range(2000):
            self.assertEqual(miss_fill(i), 2 * i)

    def test_kept_exceptions(self):
        saved.clear()
        for i in range(300):
            self.assertEqual(keep_as(i), i * 3)
            self.assertEqual(keep_via_callee(i), "k%d" % i)
        self.assertEqual(len(saved), 600)
        for k in (-4, -3, -2, -1):
            e = saved[k]
            tb = e.__traceback__
            f = tb.tb_frame
            self.assertIsNone(tb.tb_next)
            self.assertEqual(rel(tb), 3)
            self.assertIsNotNone(f.f_back)
            if isinstance(e, KeyError):
                self.assertEqual(f.f_code.co_name, "keep_as")
                self.assertEqual(f.f_locals["local_marker"], f.f_locals["i"] * 3)
            else:
                self.assertEqual(f.f_code.co_name, "keep_via_callee")
                self.assertEqual(f.f_locals["tag"], "k%d" % f.f_locals["i"])
        for e in saved[:3]:
            e.__traceback__.tb_frame.clear()
            self.assertEqual(e.__traceback__.tb_frame.f_locals, {})
        saved.clear()

    def test_format_in_callee(self):
        for i in range(300):
            text = handler_formats(i)
        lines = text.splitlines()
        self.assertTrue(lines[-1].startswith("IndexError"))
        self.assertIn("in handler_formats", text)

    def test_new_exception_and_reraise(self):
        for i in range(300):
            try:
                new_in_handler(i)
            except RuntimeError as exc:
                e = exc
            self.assertEqual(e.__context__.args, (i,))
            self.assertEqual(rel(e.__context__.__traceback__), 2)
            self.assertEqual(e.__context__.__traceback__.tb_frame.f_code.co_name, "new_in_handler")
            tb = e.__traceback__
            while tb.tb_next:
                tb = tb.tb_next
            self.assertEqual((tb.tb_frame.f_code.co_name, rel(tb)), ("new_in_handler", 4))
            try:
                bare_reraise(i)
            except ValueError as exc:
                tb = exc.__traceback__
            while tb.tb_next:
                tb = tb.tb_next
            self.assertEqual((tb.tb_frame.f_code.co_name, rel(tb)), ("bare_reraise", 2))

    def test_frames_and_exc_info(self):
        for i in range(300):
            self.assertEqual(getframe_in_handler(i)[0], "getframe_in_handler")
            self.assertEqual(nested(i), ("a",))
            t, v, tb = own_exc_info(i)
            self.assertIs(t, ZeroDivisionError)
            self.assertEqual((tb.tb_frame.f_code.co_name, rel(tb)), ("own_exc_info", 2))
            tb = with_exit(i)
            self.assertEqual(tb.tb_frame.f_locals["q"], i + 100)
            self.assertEqual(rel(tb), 4)

    def test_finalizer_and_suppress(self):
        log.clear()
        for i in range(500):
            self.assertEqual(finalizer_timing(i), i)
            self.assertEqual(log[-1], i)
            self.assertIsNone(suppressed({}))
            self.assertEqual(suppressed({"a": i}), i)


class IntFromTextTest(unittest.TestCase):
    def test_parses_and_errors(self):
        long_text = "9" * 5000
        for i in range(500):
            self.assertEqual(parse(" 12 "), 12)
            self.assertEqual(parse("1_000"), 1000)
            self.assertEqual(parse("+5"), 5)
            self.assertEqual(parse("-0"), 0)
            self.assertEqual(parse("١٢"), 12)
            self.assertEqual(parse("x%d" % (i % 3)), "invalid literal for int() with base 10: 'x%d'" % (i % 3))
            self.assertEqual(parse(""), "invalid literal for int() with base 10: ''")
            self.assertEqual(parse("1__0"), "invalid literal for int() with base 10: '1__0'")
            self.assertIn("Exceeds the limit", parse(long_text))
            self.assertEqual(parse(str(10**30)), 10**30)


if __name__ == "__main__":
    unittest.main()
