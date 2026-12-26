"""What cProfile counts: Python functions, C functions, and what calls what."""
import cProfile
import sys
import threading
import unittest


def leaf(x):
    return len([x])


def total(n):
    out = 0
    for i in range(n):
        out += leaf(i)
    return out


def boom(x):
    if x % 2:
        raise KeyError(x)
    return x


def catches(n):
    seen = 0
    for i in range(n):
        try:
            boom(i)
        except KeyError:
            seen += 1
    return seen


def numbers(n):
    try:
        for i in range(n):
            yield i
    finally:
        leaf(0)


def fact(n):
    return 1 if n < 2 else n * fact(n - 1)


class Point:
    def __init__(self, x):
        self.x = abs(x)

    def norm(self):
        return max(self.x, 0)


def stats(profile):
    """{name: (calls, recursive calls, {callee: (calls, recursive calls)})}"""
    def name(code):
        return code if isinstance(code, str) else code.co_qualname
    return {name(e.code): (e.callcount, e.reccallcount,
                           {name(c.code): (c.callcount, c.reccallcount)
                            for c in e.calls or ()})
            for e in profile.getstats()}


def profiled(f, *args):
    p = cProfile.Profile()
    p.enable()
    try:
        f(*args)
    finally:
        p.disable()
    return stats(p)


LEN = '<built-in method builtins.len>'


class Counts(unittest.TestCase):
    def test_functions(self):
        # (Warm code, and code that gets hot under the profiler.)
        for n in (3, 5000):
            s = profiled(total, n)
            self.assertEqual(s['total'], (1, 0, {'leaf': (n, 0)}))
            self.assertEqual(s['leaf'], (n, 0, {LEN: (n, 0)}))
            self.assertEqual(s[LEN], (n, 0, {}))

    def test_recursion(self):
        s = profiled(fact, 10)
        self.assertEqual(s['fact'], (10, 9, {'fact': (9, 8)}))

    def test_exceptions(self):
        for n in (4, 3000):
            s = profiled(catches, n)
            self.assertEqual(s['catches'], (1, 0, {'boom': (n, 0)}))
            self.assertEqual(s['boom'], (n, 0, {}))

    def test_generators(self):
        s = profiled(lambda: list(numbers(5)))
        self.assertEqual(s['numbers'], (6, 0, {'leaf': (1, 0)}))

        def left():
            g = numbers(5)
            next(g)
            g.close()
        s = profiled(left)
        self.assertEqual(s['numbers'][0], 2)
        self.assertEqual(s['leaf'][0], 1)
        self.assertIn("<method 'close' of 'generator' objects>", s)

    def test_methods(self):
        def f():
            for i in range(50):
                Point(-i).norm()
        s = profiled(f)
        self.assertEqual(s['Point.__init__'],
                         (50, 0, {'<built-in method builtins.abs>': (50, 0)}))
        self.assertEqual(s['Point.norm'],
                         (50, 0, {'<built-in method builtins.max>': (50, 0)}))

    def test_what_counts_as_a_c_function(self):
        def f():
            out = []
            out.append(1)
            list.append(out, 2)
            out.sort(key=lambda x: -x)
            str.join(',', ['a'])
            (3).__add__(4)          # a slot's wrapper
            dict(a=1)               # a class
            len(*[out])
            int.from_bytes(b'a')
        s = profiled(f)
        del s["<method 'disable' of '_lsprof.Profiler' objects>"]
        name = 'Counts.test_what_counts_as_a_c_function.<locals>.'
        self.assertEqual(s.pop(name + 'f')[:2], (1, 0))
        self.assertEqual(s.pop(name + 'f.<locals>.<lambda>'), (2, 0, {}))
        self.assertEqual(
            sorted((k, v[0]) for k, v in s.items() if 'from_bytes' not in k),
            [(LEN, 1),
             ("<method 'append' of 'list' objects>", 2),
             ("<method 'join' of 'str' objects>", 1),
             ("<method 'sort' of 'list' objects>", 1)])

    def test_flags(self):
        p = cProfile.Profile()
        p.enable(builtins=False)
        total(3)
        p.disable()
        self.assertNotIn(LEN, stats(p))
        p = cProfile.Profile()
        p.enable(subcalls=False)
        total(3)
        p.disable()
        self.assertEqual(stats(p)['total'], (1, 0, {}))
        self.assertEqual(stats(p)['leaf'], (3, 0, {}))

    def test_threads(self):
        # The profiler is a tool of the process's.
        p = cProfile.Profile()
        p.enable()
        t = threading.Thread(target=total, args=(20,))
        t.start()
        t.join()
        p.disable()
        self.assertEqual(stats(p)['leaf'][0], 20)

    def test_again_and_again(self):
        p = cProfile.Profile()
        for i in range(30):
            p.enable()
            total(4)
            p.disable()
            self.assertEqual(total(4), 4)
        self.assertEqual(stats(p)['leaf'][0], 120)
        p.clear()
        self.assertEqual(stats(p), {})

    def test_one_at_a_time(self):
        p = cProfile.Profile()
        p.enable()
        try:
            self.assertEqual(sys.monitoring.get_tool(2), 'cProfile')
            with self.assertRaises(ValueError):
                cProfile.Profile().enable()
        finally:
            p.disable()
        self.assertIsNone(sys.monitoring.get_tool(2))
        p.disable()

    def test_a_timer(self):
        now = [0]

        def timer():
            now[0] += 1
            return now[0]
        p = cProfile.Profile(timer, 0.5)
        p.enable()
        total(3)
        p.disable()
        s = stats(p)
        self.assertEqual(s['total'], (1, 0, {'leaf': (3, 0)}))
        self.assertEqual(s['leaf'], (3, 0, {LEN: (3, 0)}))
        e = [e for e in p.getstats()
             if getattr(e.code, 'co_name', '') == 'leaf'][0]
        # In, `len` in, `len` out, out.
        self.assertEqual((e.totaltime, e.inlinetime), (4.5, 3.0))

    def test_times_add_up(self):
        p = cProfile.Profile()
        p.enable()
        total(2000)
        p.disable()
        by = {getattr(e.code, 'co_name', e.code): e for e in p.getstats()}
        t, l, n = by['total'], by['leaf'], by[LEN]
        self.assertGreater(n.totaltime, 0)
        self.assertGreater(l.totaltime, n.totaltime)
        self.assertGreater(t.totaltime, l.totaltime)
        self.assertAlmostEqual(t.totaltime, t.inlinetime + l.totaltime)
        self.assertAlmostEqual(l.totaltime, l.inlinetime + n.totaltime)

    def test_beside_another_tool(self):
        mon = sys.monitoring
        lines, calls = [], []
        mon.use_tool_id(1, 'lines')
        try:
            mon.register_callback(1, mon.events.LINE,
                                  lambda c, line: lines.append(c.co_name))
            mon.register_callback(1, mon.events.CALL,
                                  lambda c, at, f, a: calls.append(f))
            p = cProfile.Profile()
            mon.set_events(1, mon.events.LINE | mon.events.CALL)
            p.enable()
            total(3)
            p.disable()
            mon.set_events(1, 0)
        finally:
            mon.free_tool_id(1)
        self.assertEqual(stats(p)['leaf'], (3, 0, {LEN: (3, 0)}))
        self.assertEqual(lines.count('leaf'), 3)
        self.assertEqual(calls.count(len), 3)
        self.assertEqual(calls.count(leaf), 3)


class Odd(unittest.TestCase):
    def test_exceptional_ways_in_and_out(self):
        mon = sys.monitoring
        E = mon.events
        log = []

        def note(what):
            def callback(code, offset, exc):
                if code.co_filename == __file__:
                    log.append((what, code.co_name, type(exc).__name__))
            return callback
        mon.use_tool_id(1, 'odd')
        try:
            mon.register_callback(1, E.PY_UNWIND, note('out'))
            mon.register_callback(1, E.PY_THROW, note('in'))
            for i in range(600):
                catches(2)
            mon.set_events(1, E.PY_UNWIND | E.PY_THROW)
            self.assertEqual(catches(600), 300)
            g = numbers(3)
            next(g)
            try:
                g.throw(IndexError)
            except IndexError:
                pass
            mon.set_events(1, 0)
        finally:
            mon.free_tool_id(1)
        self.assertEqual(log[:300], [('out', 'boom', 'KeyError')] * 300)
        self.assertEqual(log[300:], [('in', 'numbers', 'IndexError'),
                                     ('out', 'numbers', 'IndexError')])

    def test_calls_with_their_ends_or_without(self):
        mon = sys.monitoring
        E = mon.events
        mon.use_tool_id(1, 'calls')
        try:
            with self.assertRaises(ValueError):
                mon.set_events(1, E.CALL | E.C_RETURN)
            mon.set_events(1, E.CALL | E.C_RETURN | E.C_RAISE)
            self.assertEqual(mon.get_events(1), E.CALL)
            mon.set_events(1, 0)
        finally:
            mon.free_tool_id(1)


if __name__ == '__main__':
    unittest.main()
