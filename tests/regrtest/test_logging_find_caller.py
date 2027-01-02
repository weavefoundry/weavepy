"""Logger.findCaller answers from the running stack with no frame object
made. Its file, line and function must be the ones the frame walk finds,
for every call shape and stack level, warm and cold."""

import asyncio
import functools
import io
import logging
import sys
import threading
import unittest

LOG = logging.getLogger("test.find_caller")
LOG.propagate = False
LOG.setLevel(logging.DEBUG)


def walk(stacklevel=1, depth=1):
    """What findCaller's frame walk gives for the caller `depth` levels up
    this helper's own caller (file, line, function)."""
    f = sys._getframe(depth)
    internal = logging._is_internal_frame
    while stacklevel > 1:
        nxt = f.f_back
        if nxt is None:
            break
        f = nxt
        if not internal(f):
            stacklevel -= 1
    return f.f_code.co_filename, f.f_lineno, f.f_code.co_name


class Keep(logging.Handler):
    def __init__(self):
        super().__init__()
        self.records = []

    def emit(self, record):
        self.records.append(record)


class Case(unittest.TestCase):
    def setUp(self):
        self.keep = Keep()
        LOG.handlers[:] = [self.keep]

    def tearDown(self):
        LOG.handlers[:] = []

    def last(self):
        r = self.keep.records[-1]
        return r.pathname, r.lineno, r.funcName

    def check(self, want):
        self.assertEqual(self.last(), want)
        self.keep.records.clear()


class TestPlainCalls(Case):
    def test_function(self):
        def f():
            LOG.warning("x"); return walk()
        for _ in range(300):
            self.check(f())

    def test_module_file(self):
        def f():
            LOG.warning("x"); return walk()
        want = f()
        self.assertEqual(want[0], __file__)
        self.assertEqual(want[2], "f")
        self.assertEqual(self.last(), want)

    def test_method(self):
        class C:
            def m(self):
                LOG.error("x %s", 1); return walk()
        c = C()
        for _ in range(300):
            self.check(c.m())

    def test_each_level_method(self):
        def f(i):
            if i == 0:
                LOG.debug("d"); return walk()
            if i == 1:
                LOG.info("i"); return walk()
            if i == 2:
                LOG.warning("w"); return walk()
            if i == 3:
                LOG.error("e"); return walk()
            if i == 4:
                LOG.critical("c"); return walk()
            LOG.log(logging.WARNING, "l"); return walk()
        for n in range(600):
            self.check(f(n % 6))

    def test_lambda(self):
        f = lambda: (LOG.warning("x"), walk())[1]
        for _ in range(300):
            self.check(f())

    def test_nested_calls(self):
        def a():
            LOG.warning("x"); return walk()
        def b():
            return a()
        def c():
            return b()
        for _ in range(300):
            self.check(c())

    def test_lines_move(self):
        def f(i):
            if i % 3 == 0:
                LOG.warning("a"); return walk()
            elif i % 3 == 1:
                LOG.warning("b"); return walk()
            LOG.warning("c"); return walk()
        seen = set()
        for i in range(300):
            want = f(i)
            seen.add(want[1])
            self.check(want)
        self.assertEqual(len(seen), 3)

    def test_multi_line_call(self):
        def f():
            LOG.warning(
                "x %s %s",
                1,
                2,
            ); return walk()
        for _ in range(200):
            want = f()
            got = self.last()
            self.keep.records.clear()
            self.assertEqual(got[0], want[0])
            self.assertEqual(got[2], want[2])
            self.assertLessEqual(abs(got[1] - want[1]), 5)

    def test_exception_handler(self):
        def f():
            try:
                raise ValueError("v")
            except ValueError:
                LOG.exception("x"); return walk()
        for _ in range(200):
            self.check(f())

    def test_finally(self):
        def f():
            try:
                pass
            finally:
                LOG.warning("x"); want = walk()
            return want
        for _ in range(200):
            self.check(f())

    def test_with_block(self):
        lock = threading.Lock()
        def f():
            with lock:
                LOG.warning("x"); return walk()
        for _ in range(200):
            self.check(f())


class TestStackLevels(Case):
    def test_levels(self):
        def a(level):
            LOG.warning("x", stacklevel=level); return walk(level)
        def b(level):
            return a(level)
        def c(level):
            return b(level)
        for i in range(400):
            self.check(c(1 + i % 4))

    def test_wrapper(self):
        def log(msg):
            LOG.warning(msg, stacklevel=2)
        def f():
            log("x"); return walk()
        for _ in range(300):
            self.check(f())

    def test_level_past_the_top(self):
        def f():
            LOG.warning("x", stacklevel=10_000); return walk(10_000)
        for _ in range(50):
            self.check(f())

    def test_level_zero_and_negative(self):
        def f(level):
            LOG.warning("x", stacklevel=level)
        for level in (0, -1, -5):
            for _ in range(50):
                f(level)
                path, line, func = self.last()
                self.keep.records.clear()
                self.assertEqual(func, "findCaller")
                self.assertEqual(path, logging.__file__)

    def test_find_caller_directly(self):
        def f():
            return LOG.findCaller(), walk()
        for _ in range(200):
            got, want = f()
            self.assertEqual(got, want + (None,))

    def test_find_caller_levels_directly(self):
        def a(level):
            return LOG.findCaller(False, level), walk(level)
        def b(level):
            return a(level)
        for i in range(300):
            got, want = b(1 + i % 3)
            self.assertEqual(got, want + (None,))

    def test_stack_info(self):
        def f():
            LOG.warning("x", stack_info=True); return walk()
        for _ in range(20):
            want = f()
            r = self.keep.records[-1]
            self.assertIn("Stack (most recent call last):", r.stack_info)
            self.assertIn("in f", r.stack_info)
            self.check(want)

    def test_stack_info_matches_plain(self):
        def f():
            return LOG.findCaller(True)[:3], LOG.findCaller(False)[:3]
        for _ in range(50):
            a, b = f()
            self.assertEqual(a, b)


class TestOtherFrames(Case):
    def test_generator(self):
        def gen(n):
            for _ in range(n):
                LOG.warning("x"); yield walk()
        for want in gen(300):
            self.check(want)

    def test_generator_in_list(self):
        def gen(n):
            for _ in range(n):
                LOG.warning("x"); yield walk(), self.last()
        for want, got in list(gen(300)):
            self.assertEqual(got, want)

    def test_generator_expression(self):
        def f():
            return list((LOG.warning("x"), walk(), self.last())[1:] for _ in range(100))
        for want, got in f():
            self.assertEqual(got, want)

    def test_comprehension(self):
        def f():
            return [(LOG.warning("x"), walk(), self.last())[1:] for _ in range(100)]
        for _ in range(5):
            for want, got in f():
                self.assertEqual(got, want)

    def test_class_body(self):
        for _ in range(50):
            class C:
                LOG.warning("x"); want = walk()
            self.check(C.want)

    def test_sort_key(self):
        out = []
        def key(x):
            LOG.warning("x"); out.append((walk(), self.last())); return x
        for _ in range(30):
            sorted([3, 1, 2], key=key)
        self.assertEqual(len(out), 90)
        for want, got in out:
            self.assertEqual(got, want)

    def test_map_callback(self):
        def cb(x):
            LOG.warning("x"); return walk(), self.last()
        for _ in range(30):
            for want, got in map(cb, range(5)):
                self.assertEqual(got, want)

    def test_partial(self):
        def cb(a, b):
            LOG.warning("x"); return walk(), self.last()
        p = functools.partial(cb, 1)
        for _ in range(200):
            want, got = p(2)
            self.assertEqual(got, want)

    def test_property(self):
        outer = self
        class C:
            @property
            def p(self):
                LOG.warning("x"); return walk(), outer.last()
        c = C()
        for _ in range(200):
            want, got = c.p
            self.assertEqual(got, want)

    def test_dunder(self):
        outer = self
        class C:
            def __getitem__(self, i):
                LOG.warning("x"); return walk(), outer.last()
            def __len__(self):
                LOG.warning("x"); outer.seen = (walk(), outer.last()); return 0
        c = C()
        for i in range(200):
            want, got = c[i]
            self.assertEqual(got, want)
            len(c)
            self.assertEqual(self.seen[1], self.seen[0])

    def test_del(self):
        outer = self
        seen = []
        class C:
            def __del__(self):
                LOG.warning("x"); seen.append((walk(), outer.last()))
        for _ in range(100):
            C()
        import gc
        gc.collect()
        self.assertEqual(len(seen), 100)
        for want, got in seen:
            self.assertEqual(got, want)

    def test_thread(self):
        seen = []
        def work():
            for _ in range(200):
                LOG.warning("x"); seen.append((walk(), self.last()))
        t = threading.Thread(target=work)
        t.start()
        t.join()
        self.assertEqual(len(seen), 200)
        for want, got in seen:
            self.assertEqual(got, want)

    def test_coroutine(self):
        async def inner():
            LOG.warning("x"); return walk(), self.last()
        async def main():
            out = []
            for _ in range(200):
                out.append(await inner())
                await asyncio.sleep(0)
            return out
        for want, got in asyncio.run(main()):
            self.assertEqual(got, want)

    def test_tasks(self):
        async def inner(i):
            await asyncio.sleep(0)
            LOG.warning("x %s", i); return walk(), self.last()
        async def main():
            return await asyncio.gather(*(inner(i) for i in range(50)))
        for want, got in asyncio.run(main()):
            self.assertEqual(got, want)

    def test_exec(self):
        ns = {"LOG": LOG, "walk": walk}
        code = compile("LOG.warning('x'); want = walk()", "<made up>", "exec")
        for _ in range(50):
            exec(code, ns)
            self.assertEqual(ns["want"][0], "<made up>")
            self.assertEqual(ns["want"][2], "<module>")
            self.check(ns["want"])

    def test_recursion(self):
        def f(n):
            if n:
                return f(n - 1)
            LOG.warning("x", stacklevel=3); return walk(3)
        for _ in range(100):
            self.check(f(5))


class TestHooks(Case):
    def test_subclass_find_caller(self):
        calls = []
        class L(logging.Logger):
            def findCaller(self, stack_info=False, stacklevel=1):
                calls.append(stacklevel)
                return super().findCaller(stack_info, stacklevel + 1)
        log = L("sub")
        log.addHandler(self.keep)
        def f():
            log.warning("x"); return walk()
        for _ in range(100):
            self.check(f())
        self.assertEqual(calls, [1] * 100)

    def test_replaced_currentframe(self):
        def f():
            LOG.warning("x"); return walk()
        for _ in range(100):
            self.check(f())
        seen = []
        plain = logging.currentframe
        def mine():
            seen.append(1)
            return sys._getframe(1)
        logging.currentframe = mine
        try:
            for _ in range(20):
                self.check(f())
        finally:
            logging.currentframe = plain
        self.assertEqual(len(seen), 20)
        for _ in range(20):
            self.check(f())
        self.assertEqual(len(seen), 20)

    def test_replaced_internal_test(self):
        def f():
            LOG.warning("x"); return walk()
        seen = []
        plain = logging._is_internal_frame
        def mine(frame):
            seen.append(1)
            return plain(frame)
        logging._is_internal_frame = mine
        try:
            for _ in range(20):
                f()
        finally:
            logging._is_internal_frame = plain
        self.assertTrue(seen)

    def test_no_srcfile(self):
        def f():
            LOG.warning("x")
        for _ in range(100):
            f()
        plain = logging._srcfile
        logging._srcfile = None
        try:
            for _ in range(20):
                f()
                self.assertEqual(self.last(), ("(unknown file)", 0, "(unknown function)"))
        finally:
            logging._srcfile = plain
        f()
        self.assertEqual(self.last()[2], "f")

    def test_other_srcfile(self):
        def log(msg):
            LOG.warning(msg)
        def f():
            log("x"); return walk()
        want = f()
        self.assertEqual(self.last()[2], "log")
        plain = logging._srcfile
        try:
            # With this file named as the internal one, the walk runs out
            # of frames and stops at the outermost.
            logging._srcfile = __file__
            f()
            path, line, func = self.last()
            self.assertNotEqual(func, "log")
        finally:
            logging._srcfile = plain
        f()
        self.assertEqual(self.last()[2], "log")

    def test_trace_function(self):
        def f():
            LOG.warning("x"); return walk()
        for _ in range(100):
            self.check(f())
        events = []
        def tracer(frame, event, arg):
            events.append(event)
            return None
        sys.settrace(tracer)
        try:
            want = f()
        finally:
            sys.settrace(None)
        self.check(want)
        self.assertTrue(events)

    def test_formatted_output(self):
        stream = io.StringIO()
        h = logging.StreamHandler(stream)
        h.setFormatter(logging.Formatter("%(filename)s:%(funcName)s:%(lineno)d:%(message)s"))
        LOG.handlers[:] = [h]
        def f(i):
            LOG.warning("m%d", i); return walk()
        wants = [f(i) for i in range(200)]
        lines = stream.getvalue().splitlines()
        self.assertEqual(len(lines), 200)
        import os
        for i, (line, want) in enumerate(zip(lines, wants)):
            self.assertEqual(line, "%s:%s:%d:m%d" % (os.path.basename(want[0]), want[2], want[1], i))

    def test_frames_stay_usable(self):
        def f():
            LOG.warning("x")
            fr = sys._getframe()
            return fr.f_code.co_name, fr.f_back.f_code.co_name, fr.f_lineno
        for _ in range(200):
            name, back, line = f()
            self.assertEqual(name, "f")
            self.assertEqual(back, "test_frames_stay_usable")

    def test_locals_survive(self):
        def f(a, b):
            c = a + b
            LOG.warning("x %s", c)
            d = c * 2
            return a, b, c, d
        for i in range(300):
            self.assertEqual(f(i, 1), (i, 1, i + 1, 2 * i + 2))


if __name__ == "__main__":
    unittest.main()
