"""Monitoring events of code that already runs on the fast paths."""

import sys
import threading
import unittest

mon = sys.monitoring
E = mon.events
TOOL = 3


def add(a, b):
    return a + b


def pick(n):
    if n > 2:
        r = "big"
    else:
        r = "small"
    return r


def total(n):
    t = 0
    for i in range(n):
        t += i
    return t


def count(n):
    for i in range(n):
        yield i


def lazy(n):
    yield from count(n)


def spin(n):
    while n: n -= 1
    return n


def caught(x):
    try:
        raise KeyError(x)
    except KeyError:
        r = 1
    return r


def outer(n):
    return add(n, 1) + add(n, 2)


class Box:
    def __init__(self, v):
        self.v = v

    @property
    def twice(self):
        return self.v * 2

    def get(self):
        return self.v


def boxes(n):
    b = Box(n)
    return b.twice + b.get()


class Steps:
    def __init__(self, n):
        self.n = n

    def __iter__(self):
        return self

    def __next__(self):
        if self.n == 0:
            raise StopIteration
        self.n -= 1
        return self.n


def answers():
    yield 1
    return 42


def relays():
    got = yield from answers()
    yield from [got]


def walks():
    for x in count(2):
        pass
    for x in [1, 2]:
        pass
    a, b = count(2)
    return sum(count(3)) + x + b


def answered():
    for x in answers():
        pass


def steps():
    for x in Steps(2):
        pass


class Room:
    def __enter__(self):
        return self

    def __exit__(self, *exc):
        return False


def visits(room):
    with room:
        return 1


def here(func, line):
    return func.__code__.co_firstlineno + line


class Places(unittest.TestCase):
    def setUp(self):
        mon.use_tool_id(TOOL, "places")
        self.log = []

    def tearDown(self):
        mon.set_events(TOOL, 0)
        for f in (add, pick, total, count, lazy, spin, caught, outer):
            mon.set_local_events(TOOL, f.__code__, 0)
        for bit in (E.PY_START, E.PY_RESUME, E.PY_RETURN, E.PY_YIELD, E.LINE,
                    E.BRANCH_LEFT, E.BRANCH_RIGHT):
            mon.register_callback(TOOL, bit, None)
        for bit in (E.CALL, E.C_RETURN, E.RAISE, E.STOP_ITERATION):
            mon.register_callback(TOOL, bit, None)
        mon.free_tool_id(TOOL)

    def listen(self, event, name, off=False):
        def callback(code, *args):
            if code.co_filename != __file__ or code in HIDDEN:
                return None
            self.log.append((name, code.co_name, *args))
            return mon.DISABLE if off else None

        HIDDEN.add(callback.__code__)
        mon.register_callback(TOOL, event, callback)

    def lines(self, func, *args):
        self.log.clear()
        mon.set_events(TOOL, E.LINE)
        try:
            func(*args)
        finally:
            mon.set_events(TOOL, 0)
        first = func.__code__.co_firstlineno
        return [n - first for _, name, n in self.log
                if name == func.__name__]

    def test_lines_of_warm_functions(self):
        for _ in range(3000):
            pick(1), pick(5), total(3), caught(1), spin(2)
        self.listen(E.LINE, "line")
        for _ in range(3):
            self.assertEqual(self.lines(pick, 5), [1, 2, 5])
            self.assertEqual(self.lines(pick, 1), [1, 4, 5])
            self.assertEqual(self.lines(total, 2), [1, 2, 3, 2, 3, 2, 4])
            self.assertEqual(self.lines(caught, 1), [1, 2, 3, 4, 5])
            # A loop on one line is one line.
            self.assertEqual(self.lines(spin, 3), [1, 2])
            self.assertEqual(self.lines(spin, 0), [1, 2])

    def test_callees_of_warm_functions(self):
        for _ in range(3000):
            outer(1), boxes(2)
        self.listen(E.PY_START, "start")
        self.listen(E.PY_RETURN, "return")
        mon.set_events(TOOL, E.PY_START | E.PY_RETURN)
        outer(1)
        boxes(2)
        mon.set_events(TOOL, 0)
        got = [(e, name, *rest[1:]) for e, name, *rest in self.log]
        self.assertEqual(got, [
            ("start", "outer"),
            ("start", "add"), ("return", "add", 2),
            ("start", "add"), ("return", "add", 3),
            ("return", "outer", 5),
            ("start", "boxes"),
            ("start", "__init__"), ("return", "__init__", None),
            ("start", "twice"), ("return", "twice", 4),
            ("start", "get"), ("return", "get", 2),
            ("return", "boxes", 6),
        ])
        self.log.clear()
        self.assertEqual(outer(1), 5)
        self.assertEqual(self.log, [])

    def test_disable_leaves_the_rest(self):
        for _ in range(3000):
            pick(1)
        self.listen(E.LINE, "line", off=True)
        mon.set_local_events(TOOL, pick.__code__, E.LINE)
        line = [pick.__code__.co_firstlineno + k for k in range(6)]
        for _ in range(500):
            self.assertEqual(pick(1), "small")
        self.assertEqual([n for *_, n in self.log],
                         [line[1], line[4], line[5]])
        # A line that the hot runs never came to still tells.
        for _ in range(500):
            self.assertEqual(pick(9), "big")
        self.assertEqual([n for *_, n in self.log],
                         [line[1], line[4], line[5],
                          # (The `return` is there once for each side.)
                          line[2], line[5]])
        for _ in range(3000):
            pick(9), pick(1)
        self.assertEqual(len(self.log), 5)
        mon.restart_events()
        pick(1)
        self.assertEqual(len(self.log), 8)

    def test_generators(self):
        for _ in range(3000):
            sum(count(3)), list(lazy(2))
        self.listen(E.PY_START, "start")
        self.listen(E.PY_RESUME, "resume")
        self.listen(E.PY_YIELD, "yield")
        self.listen(E.PY_RETURN, "return")
        mon.set_events(TOOL, E.PY_START | E.PY_RESUME | E.PY_YIELD
                       | E.PY_RETURN)
        self.assertEqual(sum(count(2)), 1)
        mon.set_events(TOOL, 0)
        got = [(e, name, *rest[1:]) for e, name, *rest in self.log]
        self.assertEqual(got, [
            ("start", "count"), ("yield", "count", 0),
            ("resume", "count"), ("yield", "count", 1),
            ("resume", "count"), ("return", "count", None),
        ])

    def test_branches(self):
        for _ in range(3000):
            pick(1), total(2)
        self.listen(E.BRANCH_LEFT, "left")
        self.listen(E.BRANCH_RIGHT, "right")
        mon.set_events(TOOL, E.BRANCH_LEFT | E.BRANCH_RIGHT)
        pick(1), pick(5), total(2)
        mon.set_events(TOOL, 0)
        got = [(e, name) for e, name, *_ in self.log]
        self.assertEqual(got, [
            ("right", "pick"), ("left", "pick"),
            ("left", "total"), ("left", "total"), ("right", "total"),
        ])

    def test_events_set_from_the_start(self):
        # What a coverage tool does: a code object's lines are asked for as
        # it first starts.
        seen = []

        def start(code, offset):
            if code.co_filename == __file__ and code.co_name == "fresh":
                mon.set_local_events(TOOL, code, E.LINE)
            return mon.DISABLE

        def line(code, number):
            seen.append(number - code.co_firstlineno)
            return mon.DISABLE

        ns = {}
        source = ("def fresh(n):\n"
                  "    if n:\n"
                  "        n = 1\n"
                  "    return n\n"
                  "def use(n):\n"
                  "    return fresh(n)\n")
        exec(compile(source, __file__, "exec"), ns)
        mon.register_callback(TOOL, E.PY_START, start)
        mon.register_callback(TOOL, E.LINE, line)
        mon.set_events(TOOL, E.PY_START)
        for _ in range(2000):
            ns["use"](0)
        self.assertEqual(seen, [1, 3])
        for _ in range(2000):
            ns["use"](4)
        self.assertEqual(seen, [1, 3, 2])

    def test_other_threads(self):
        self.listen(E.PY_START, "start")
        mon.set_events(TOOL, E.PY_START)
        t = threading.Thread(target=add, args=(1, 2))
        t.start()
        t.join()
        mon.set_events(TOOL, 0)
        self.assertIn(("start", "add", 0), [x[:2] + (0,) for x in self.log])

    def test_a_callback_that_raises(self):
        def line(code, number):
            if code is pick.__code__ and number == here(pick, 5):
                raise ValueError("no")

        for _ in range(3000):
            pick(1)
        mon.register_callback(TOOL, E.LINE, line)
        mon.set_events(TOOL, E.LINE)
        try:
            pick(1)
        except ValueError as e:
            tb = e.__traceback__
        finally:
            mon.set_events(TOOL, 0)
        while tb.tb_frame.f_code is not pick.__code__:
            tb = tb.tb_next
        self.assertEqual(tb.tb_lineno, here(pick, 5))
        self.assertEqual(pick(1), "small")

    def test_with_a_trace_function(self):
        self.listen(E.LINE, "line")
        traced = []

        def tracer(frame, event, arg):
            if frame.f_code is pick.__code__:
                traced.append(event)
            return tracer

        mon.set_events(TOOL, E.LINE)
        old = sys.gettrace()
        sys.settrace(tracer)
        pick(1)
        sys.settrace(old)
        self.log.clear()
        pick(1)
        mon.set_events(TOOL, 0)
        self.assertEqual(traced, ["call", "line", "line", "line", "return"])
        first = pick.__code__.co_firstlineno
        self.assertEqual([n - first for _, name, n in self.log
                          if name == "pick"], [1, 4, 5])

    def test_ends_of_iterators(self):
        # Only an iterator that raises `StopIteration` has raised anything.
        self.listen(E.RAISE, "raise")
        for _ in range(30):
            walks(), steps()
        mon.set_events(TOOL, E.RAISE)
        walks()
        self.assertEqual(self.log, [])
        steps()
        mon.set_events(TOOL, 0)
        self.assertEqual([(name, type(exc)) for _, name, _, exc in self.log],
                         [("__next__", StopIteration),
                          ("steps", StopIteration)])
        # (So has a generator that returns something, where a loop isn't
        # specialized for generators.)
        self.log.clear()
        mon.set_events(TOOL, E.RAISE)
        answered()
        mon.set_events(TOOL, 0)
        self.assertIn([(name, exc.value) for _, name, _, exc in self.log],
                      [[], [("answered", 42)]])

    def test_a_delegate_returns(self):
        self.listen(E.STOP_ITERATION, "stop")
        self.assertEqual(list(relays()), [1, 42])
        mon.set_events(TOOL, E.STOP_ITERATION)
        list(relays())
        mon.set_events(TOOL, 0)
        ((_, name, _, exc),) = self.log
        self.assertEqual(name, "relays")
        self.assertIs(type(exc), StopIteration)
        self.assertEqual(exc.value, 42)

        traced = []

        def tracer(frame, event, arg):
            if event == "exception":
                traced.append((frame.f_code.co_name, repr(arg[1]), arg[2]))
            return tracer

        old = sys.gettrace()
        sys.settrace(tracer)
        list(relays())
        walks()
        sys.settrace(old)
        self.assertEqual(traced, [("relays", "StopIteration(42)", None)])

    def test_with_calls_methods_of_the_object(self):
        room = Room()
        for events in E.CALL, E.CALL | E.RAISE:
            self.listen(E.CALL, "call")
            self.log.clear()
            for _ in range(3):
                mon.set_events(TOOL, events)
                visits(room)
                mon.set_events(TOOL, 0)
            calls = [(f, first) for _, name, _, f, first in self.log
                     if name == "visits"]
            self.assertEqual(calls, [(Room.__enter__, room),
                                     (Room.__exit__, room)] * 3)

    def test_calls_turned_off(self):
        # A call whose CALL is off tells nothing of its end either.
        self.listen(E.CALL, "call", off=True)
        self.listen(E.C_RETURN, "end")
        for events in E.CALL, E.CALL | E.RAISE:
            mon.restart_events()
            self.log.clear()
            mon.set_events(TOOL, events)
            for _ in range(3):
                total(2)
            mon.set_events(TOOL, 0)
            self.assertEqual([row[0] for row in self.log
                              if row[1] == "total"], ["call", "end"])


HIDDEN = {Places.tearDown.__code__, Places.lines.__code__}


if __name__ == "__main__":
    unittest.main()
