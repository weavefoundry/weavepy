"""Branch events whose other side comes late: code that has long been hot.

A tool that turns an event off where it fired, as coverage tools do, still
waits for the side of each branch that hasn't been taken, and for the ends
of loops that were left some other way.
"""

import sys
import unittest

M = sys.monitoring
E = M.events
TOOL = 4
HOT = 700


def either(x, limit):
    if x > limit:
        return "over"
    return "under"


def inner(x, limit):
    if x != limit:
        pass
    else:
        x = -1
    return x


def calls_inner(n, limit):
    total = 0
    for i in range(n):
        total += inner(i, limit)
    return total


def none_side(x):
    if x is None:
        return 0
    return 1


def not_none_side(x):
    if x is not None:
        return len(x)
    return 0


def truth(x):
    if x:
        return 1
    return 2


def negated(x):
    if not x:
        return 1
    return 2


def first_big(xs, limit):
    for x in xs:
        if x > limit:
            break
    else:
        return None
    return x


def nested(rows, stop):
    n = 0
    for row in rows:
        for x in row:
            if x == stop:
                return n
            n += x
    return -n


def gen(xs, limit):
    for x in xs:
        if x > limit:
            yield x


def picks(a, b):
    c = (a
         if b else
         a + 1)
    return c


def while_loop(n, stop):
    i = 0
    while i < n:
        i += 1
        if i == stop:
            return "stopped"
    return "ended"


class Truth:
    def __init__(self, value):
        self.value = value

    def __bool__(self):
        return self.value


class Watch:
    """Records each event of `funcs` once, unless `keep`."""

    def __init__(self, *funcs, keep=False, lines=False):
        self.codes = [f.__code__ for f in funcs]
        self.log = []
        self.back = None if keep else M.DISABLE
        self.lines = lines
        self.fail = None

    def __enter__(self):
        M.use_tool_id(TOOL, "branch sides")
        M.register_callback(TOOL, E.BRANCH_LEFT, self.left)
        M.register_callback(TOOL, E.BRANCH_RIGHT, self.right)
        M.register_callback(TOOL, E.LINE, self.line)
        M.restart_events()
        events = E.BRANCH_LEFT | E.BRANCH_RIGHT
        if self.lines:
            events |= E.LINE
        for code in self.codes:
            M.set_local_events(TOOL, code, events)
        return self

    def __exit__(self, *exc):
        for code in self.codes:
            M.set_local_events(TOOL, code, 0)
        for event in (E.BRANCH_LEFT, E.BRANCH_RIGHT, E.LINE):
            M.register_callback(TOOL, event, None)
        M.free_tool_id(TOOL)

    @staticmethod
    def at(code, offset):
        for start, end, line in code.co_lines():
            if start <= offset < end:
                return line and line - code.co_firstlineno
        return None

    def note(self, side, code, source, dest):
        self.log.append((side, code.co_name, self.at(code, source),
                         self.at(code, dest)))
        if self.fail:
            fail, self.fail = self.fail, None
            raise fail
        return self.back

    def left(self, code, source, dest):
        return self.note("L", code, source, dest)

    def right(self, code, source, dest):
        return self.note("R", code, source, dest)

    def line(self, code, line):
        self.log.append(("line", code.co_name, line - code.co_firstlineno))
        return self.back

    def taken(self):
        log, self.log = self.log, []
        return log


class BranchSides(unittest.TestCase):
    def test_compare(self):
        with Watch(either) as w:
            for i in range(HOT):
                self.assertEqual(either(i, HOT), "under")
            self.assertEqual(w.taken(), [("R", "either", 1, 3)])
            self.assertEqual(either(HOT + 1, HOT), "over")
            self.assertEqual(w.taken(), [("L", "either", 1, 2)])
            self.assertEqual(either(HOT + 1, HOT), "over")
            self.assertEqual(w.taken(), [])

    def test_taken_late(self):
        with Watch(either) as w:
            for i in range(HOT):
                self.assertEqual(either(i, -1), "over")
            self.assertEqual(w.taken(), [("L", "either", 1, 2)])
            self.assertEqual(either(0, 5), "under")
            self.assertEqual(w.taken(), [("R", "either", 1, 3)])
            for i in range(HOT):
                self.assertEqual(either(i, HOT), "under")
            self.assertEqual(w.taken(), [])

    def test_in_a_hot_callee(self):
        with Watch(inner) as w:
            n = calls_inner(HOT, -1)
            self.assertEqual(n, sum(range(HOT)))
            self.assertEqual(w.taken(), [("L", "inner", 1, 2)])
            self.assertEqual(calls_inner(HOT, 600), n - 601)
            self.assertEqual(w.taken(), [("R", "inner", 1, 4)])
            self.assertEqual(calls_inner(HOT, 600), n - 601)
            self.assertEqual(w.taken(), [])

    def test_none(self):
        with Watch(none_side, not_none_side) as w:
            for i in range(HOT):
                self.assertEqual(none_side(None), 0)
                self.assertEqual(not_none_side([i, str(i)]), 2)
            self.assertEqual(sorted(w.taken()), [
                ("L", "none_side", 1, 2), ("L", "not_none_side", 1, 2)])
            self.assertEqual(none_side([1]), 1)
            self.assertEqual(not_none_side(None), 0)
            self.assertEqual(w.taken(), [
                ("R", "none_side", 1, 3), ("R", "not_none_side", 1, 3)])

    def test_truth(self):
        with Watch(truth, negated) as w:
            for i in range(HOT):
                self.assertEqual(truth([i]), 1)
                self.assertEqual(negated(Truth(False)), 1)
            self.assertEqual(sorted(w.taken()), [
                ("L", "negated", 1, 2), ("L", "truth", 1, 2)])
            self.assertEqual(truth(Truth(False)), 2)
            self.assertEqual(negated("x"), 2)
            self.assertEqual(w.taken(), [
                ("R", "truth", 1, 3), ("R", "negated", 1, 3)])

    def test_every_one(self):
        with Watch(either, keep=True) as w:
            for i in range(HOT):
                either(i, 9)
            self.assertEqual(
                [side for side, *_ in w.taken()], ["R"] * 10 + ["L"] * (HOT - 10))

    def test_loop_end_comes_late(self):
        xs = list(range(20))
        with Watch(first_big) as w:
            for i in range(HOT):
                self.assertEqual(first_big(xs, 7), 8)
            self.assertEqual(w.taken(), [
                ("L", "first_big", 1, 1), ("L", "first_big", 2, 2),
                ("R", "first_big", 2, 3)])
            self.assertIsNone(first_big(xs, 70))
            self.assertEqual(w.taken(), [("R", "first_big", 1, 5)])
            self.assertIsNone(first_big(iter(xs), 70))
            self.assertIsNone(first_big((x for x in xs), 70))
            self.assertEqual(first_big(xs, 7), 8)
            self.assertEqual(w.taken(), [])

    def test_loop_end_of_every_kind(self):
        kinds = [range(3), (0, 1, 2), {0: 1}, "", {1}, iter([1]),
                 (x for x in (1, 2)), enumerate([]), map(int, "12")]
        for keep in (False, True):
            for xs in kinds[:5] + [list(range(HOT))]:
                with Watch(first_big, keep=keep) as w:
                    for _ in range(3):
                        self.assertIsNone(first_big(
                            [] if xs == "" else xs, HOT))
                    ends = [e for e in w.taken()
                            if e == ("R", "first_big", 1, 5)]
                    self.assertEqual(len(ends), 3 if keep else 1)

    def test_nested(self):
        rows = [[1, 2], [3, 4], [5]]
        with Watch(nested) as w:
            for _ in range(HOT):
                self.assertEqual(nested(rows, 5), 10)
            seen = w.taken()
            self.assertEqual(len(seen), 5)
            self.assertIn(("L", "nested", 4, 5), seen)
            self.assertNotIn(("R", "nested", 2, 7), seen)
            self.assertEqual(nested(rows, 50), -15)
            self.assertEqual(w.taken(), [("R", "nested", 2, 7)])

    def test_generator(self):
        with Watch(gen) as w:
            for _ in range(HOT):
                self.assertEqual(next(gen([1, 2, 3], 1)), 2)
            self.assertEqual(w.taken(), [
                ("L", "gen", 1, 1), ("L", "gen", 2, 2), ("R", "gen", 2, 3)])
            self.assertEqual(list(gen([1, 2, 3], 1)), [2, 3])
            self.assertEqual([e[0] for e in w.taken()], ["R"])

    def test_while(self):
        with Watch(while_loop) as w:
            for _ in range(HOT):
                self.assertEqual(while_loop(9, 4), "stopped")
            self.assertNotIn(("R", "while_loop", 2, 6), w.taken())
            self.assertEqual(while_loop(9, 40), "ended")
            self.assertEqual(w.taken(), [("R", "while_loop", 2, 6)])

    def test_restart(self):
        with Watch(either, first_big) as w:
            for round in range(3):
                for i in range(HOT):
                    either(i, -1)
                    first_big([1, 2], 9)
                self.assertEqual(sorted(w.taken()), [
                    ("L", "either", 1, 2), ("L", "first_big", 1, 1),
                    ("L", "first_big", 2, 2), ("R", "first_big", 1, 5)])
                self.assertEqual(either(0, 5), "under")
                self.assertEqual(w.taken(), [("R", "either", 1, 3)])
                M.restart_events()

    def test_lines_too(self):
        with Watch(picks, either, first_big, lines=True) as w:
            for i in range(HOT):
                self.assertEqual(picks(i, True), i)
                self.assertEqual(either(i, -1), "over")
                self.assertEqual(first_big([1, 9], 5), 9)
            w.taken()
            self.assertEqual(either(0, 5), "under")
            self.assertEqual(w.taken(), [
                ("R", "either", 1, 3), ("line", "either", 3)])
            self.assertEqual(picks(1, False), 2)
            self.assertEqual(w.taken()[0], ("R", "picks", 2, 3))
            self.assertIsNone(first_big([1, 2], 5))
            self.assertEqual(w.taken(), [
                ("R", "first_big", 1, 5), ("line", "first_big", 5)])

    def test_callback_raises(self):
        with Watch(either, first_big) as w:
            for i in range(HOT):
                either(i, -1)
                first_big([1, 9], 5)
            w.taken()
            w.fail = KeyError("branch")
            with self.assertRaisesRegex(KeyError, "branch"):
                either(0, 5)
            w.fail = KeyError("loop")
            try:
                first_big([1, 2], 5)
            except KeyError as e:
                tb = e.__traceback__.tb_next
            self.assertIs(tb.tb_frame.f_code, first_big.__code__)
            self.assertEqual(tb.tb_lineno, first_big.__code__.co_firstlineno + 1)
            # An event whose callback raised isn't turned off.
            w.taken()
            self.assertEqual(either(0, 5), "under")
            self.assertIsNone(first_big([1, 2], 5))
            self.assertEqual(w.taken(), [
                ("R", "either", 1, 3), ("R", "first_big", 1, 5)])

    def test_armed_while_it_runs(self):
        log = []

        def body(xs):
            for i, x in enumerate(xs):
                if i == HOT:
                    M.set_local_events(
                        TOOL, body.__code__, E.BRANCH_LEFT | E.BRANCH_RIGHT)
                if x is None:
                    log.append(i)
            return len(log)

        with Watch() as w:
            xs = [1] * (HOT * 2)
            xs[HOT + 50] = None
            self.assertEqual(body(xs), 1)
            self.assertEqual([(e[0], e[2]) for e in w.taken()], [
                ("L", 5), ("L", 1), ("R", 2), ("R", 5), ("R", 1)])
            M.set_local_events(TOOL, body.__code__, 0)

    def test_warmed_up_in_callbacks(self):
        # Nothing fires for what a callback runs, but the code that ran there
        # fires as any other does once it's called elsewhere.
        def leaf(x):
            return x + 1

        def loop(n):
            total = 0
            for i in range(n):
                total += leaf(i)
            return total

        def numbers(n):
            for i in range(n):
                yield leaf(i)

        ours = {f.__code__: f.__name__ for f in (leaf, loop, numbers)}
        log, runs = [], []

        def start(code, offset):
            if code in ours:
                log.append(ours[code])
                if ours[code] == "loop":
                    M.set_local_events(TOOL, code, E.LINE | E.PY_RETURN)
            elif code is trigger.__code__:
                runs.append(loop(HOT) + sum(numbers(HOT)))
                return None
            return M.DISABLE

        def trigger():
            pass

        def line(code, number):
            log.append(number - code.co_firstlineno)
            return M.DISABLE

        def returned(code, offset, value):
            log.append(value)

        M.use_tool_id(TOOL, "test")
        try:
            M.register_callback(TOOL, E.PY_START, start)
            M.register_callback(TOOL, E.LINE, line)
            M.register_callback(TOOL, E.PY_RETURN, returned)
            M.restart_events()
            M.set_events(TOOL, E.PY_START)
            for _ in range(5):
                trigger()
            self.assertEqual(log, [])
            self.assertEqual(loop(3), 6)
            self.assertEqual(log, ["loop", 1, 2, 3, "leaf", 2, 4, 6])
            del log[:]
            self.assertEqual(loop(HOT), HOT * (HOT + 1) // 2)
            self.assertEqual(sum(numbers(3)), 6)
            trigger()
            self.assertEqual(loop(1), 1)
            self.assertEqual(log, [HOT * (HOT + 1) // 2, "numbers", 1])
            self.assertEqual(runs, [HOT * (HOT + 1)] * 6)
            del log[:]
            M.restart_events()
            self.assertEqual(loop(2), 3)
            self.assertEqual(log, ["loop", 1, 2, 3, "leaf", 2, 4, 3])
        finally:
            M.set_events(TOOL, 0)
            M.set_local_events(TOOL, loop.__code__, 0)
            M.free_tool_id(TOOL)


if __name__ == "__main__":
    unittest.main()
