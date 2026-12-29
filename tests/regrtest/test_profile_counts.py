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

    def test_thrown_through_yield_from(self):
        # (Where each event is told, and in which order: the exception goes
        # in, is raised where the generator waits, and is raised again where
        # `yield from` cleans up.)
        def bare():
            yield 1
            yield 2

        def catches():
            try:
                yield from bare()
            except KeyError:
                yield 5

        def relays():
            yield from bare()

        def drive():
            g = catches()
            next(g)
            g.throw(KeyError)
            g.close()
            for x in relays():
                break

        mon = sys.monitoring
        E = mon.events
        names = ('PY_START', 'PY_RESUME', 'PY_YIELD', 'PY_THROW', 'PY_UNWIND', 'RAISE',
                 'RERAISE', 'EXCEPTION_HANDLED')
        want = [
            'PY_START catches', 'PY_START bare', 'PY_YIELD bare', 'PY_YIELD catches',
            'PY_THROW bare', 'RAISE bare', 'EXCEPTION_HANDLED bare', 'RERAISE bare',
            'PY_UNWIND bare', 'PY_THROW catches', 'RAISE catches',
            'EXCEPTION_HANDLED catches', 'RERAISE catches', 'EXCEPTION_HANDLED catches',
            'PY_YIELD catches', 'PY_THROW catches', 'RAISE catches',
            'EXCEPTION_HANDLED catches', 'RERAISE catches', 'EXCEPTION_HANDLED catches',
            'RERAISE catches', 'PY_UNWIND catches',
            'PY_START relays', 'PY_START bare', 'PY_YIELD bare', 'PY_YIELD relays',
            'PY_THROW bare', 'RAISE bare', 'EXCEPTION_HANDLED bare', 'RERAISE bare',
            'PY_UNWIND bare', 'PY_THROW relays', 'RAISE relays',
            'EXCEPTION_HANDLED relays', 'RERAISE relays', 'EXCEPTION_HANDLED relays',
            'RERAISE relays', 'PY_UNWIND relays']
        log = []

        def callback(name):
            def told(code, *args):
                if code.co_name in ('bare', 'catches', 'relays'):
                    log.append(name + ' ' + code.co_name)
            return told

        mon.use_tool_id(1, 'throws')
        try:
            every = 0
            for name in names:
                mon.register_callback(1, getattr(E, name), callback(name))
                every |= getattr(E, name)
            # (Again and again: the last times by the loop that looks for
            # events everywhere.)
            for i in range(20):
                mon.set_events(1, every)
                drive()
                mon.set_events(1, 0)
                self.assertEqual(log, want)
                log.clear()
        finally:
            for name in names:
                mon.register_callback(1, getattr(E, name), None)
            mon.free_tool_id(1)

        def tracer(frame, event, arg):
            if frame.f_code.co_name == 'relays':
                log.append(event)
            return tracer

        sys.settrace(tracer)
        try:
            drive()
        finally:
            sys.settrace(None)
        self.assertEqual(log, ['call', 'line', 'return', 'call', 'exception', 'line', 'return'])

    def test_only_the_outer_generator_watched(self):
        def bare():
            yield 1
            yield 2
            yield 3

        def relays():
            yield from bare()

        def drive(n):
            for i in range(n):
                for x in relays():
                    pass
                sum(relays())

        mon = sys.monitoring
        E = mon.events
        told = []
        drive(3000)
        mon.use_tool_id(1, 'outer')
        try:
            for event in (E.PY_YIELD, E.PY_RESUME):
                mon.register_callback(1, event, lambda code, *args: told.append(code))
                mon.set_local_events(1, relays.__code__, event)
                drive(2000)
                mon.set_local_events(1, relays.__code__, 0)
                mon.register_callback(1, event, None)
                self.assertEqual(told, [relays.__code__] * 12000)
                told.clear()
        finally:
            mon.free_tool_id(1)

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


def ident(x):
    return x


def named(a, *, b=2):
    return a


def rest(a, *others, **named):
    return a


def fib(n):
    return n if n < 2 else fib(n - 1) + fib(n - 2)


def three():
    yield 1
    yield 2
    yield 3


def relays():
    yield from three()


def items():
    yield from [1, 2, 3]


def through(x):
    return boom(x)


class Kinds:
    @property
    def value(self):
        return 1

    def __getitem__(self, i):
        return i

    def __eq__(self, other):
        return True

    def __enter__(self):
        return self

    def __exit__(self, *exc):
        return True


class Child(Point):
    def __init__(self, x):
        super().__init__(x)


def calls(n):
    pair = (1,)
    for i in range(n):
        ident(i)
        ident(*pair)
        named(i)
        named(i, b=3)
        rest(i, 1, k=2)


def recurs(n):
    for i in range(n):
        fib(5)


def steps(n):
    for i in range(n):
        for x in three():
            pass
        for x in relays():
            break
        sum(three())
        list(relays())
        list(items())
        for x in items():
            pass
        g = three()
        next(g)
        g.send(None)
        g.close()


def escapes(n):
    for i in range(n):
        try:
            through(1)
        except KeyError:
            pass
        try:
            int('x')
        except ValueError:
            pass
        try:
            [].pop()
        except IndexError:
            pass


def kinds(n):
    k = Kinds()
    for i in range(n):
        k.value
        k[i]
        k == k
        with k:
            raise KeyError
        Child(i).norm()


def natives(n):
    xs = []
    for i in range(n):
        xs.append(i)
        xs.pop()
        sorted((2, 1), key=ident)
        list(map(ident, (1, 2)))
        'a b'.split()
        divmod(i, 3)


async def inner(x):
    return x


async def outer(x):
    return await inner(x)


def awaits(n):
    for i in range(n):
        c = outer(i)
        try:
            c.send(None)
        except StopIteration as e:
            e.value


class Shapes(unittest.TestCase):
    """Calls of every kind, in loops that get hot under the profiler: what
    each function counts, and what its callers do."""

    def check(self, f, **counts):
        n = 1500
        for turn in range(2):
            s = profiled(f, n)
            got = {name.replace('.', '_'): s[name][:2] for name in s
                   if name.replace('.', '_') in counts}
            self.assertEqual(got, {name: (a * n, b * n) for name, (a, b) in counts.items()})
            self.assertEqual(s[f.__name__][:2], (1, 0))

    def test_calls(self):
        self.check(calls, ident=(2, 0), named=(2, 0), rest=(1, 0))

    def test_recursion(self):
        self.check(recurs, fib=(15, 14))

    def test_generators(self):
        self.check(steps, three=(17, 0), relays=(6, 0), items=(8, 0))
        s = profiled(steps, 1500)
        self.assertEqual(s['relays'][2], {'three': (7500, 0)})
        self.assertEqual(s['<built-in method builtins.sum>'], (1500, 0, {'three': (6000, 0)}))
        self.assertEqual(s['<built-in method builtins.next>'], (1500, 0, {'three': (1500, 0)}))

    def test_exceptions(self):
        self.check(escapes, through=(1, 0), boom=(1, 0))
        s = profiled(escapes, 1500)
        self.assertEqual(s['through'], (1500, 0, {'boom': (1500, 0)}))
        self.assertEqual(s["<method 'pop' of 'list' objects>"], (1500, 0, {}))

    def test_what_operators_call(self):
        self.check(kinds, Kinds_value=(1, 0), Kinds___getitem__=(1, 0), Kinds___eq__=(1, 0),
                   Kinds___enter__=(1, 0), Kinds___exit__=(1, 0), Child___init__=(1, 0),
                   Point___init__=(1, 0), Point_norm=(1, 0))
        s = profiled(kinds, 1500)
        self.assertEqual(s['Child.__init__'][2], {'Point.__init__': (1500, 0)})

    def test_natives(self):
        self.check(natives, ident=(4, 0))
        s = profiled(natives, 1500)
        self.assertEqual(s['<built-in method builtins.sorted>'], (1500, 0, {'ident': (3000, 0)}))
        for name in ("<method 'append' of 'list' objects>", "<method 'pop' of 'list' objects>",
                     "<method 'split' of 'str' objects>", '<built-in method builtins.divmod>'):
            self.assertEqual(s[name], (1500, 0, {}), name)

    def test_coroutines(self):
        self.check(awaits, outer=(1, 0), inner=(1, 0))
        s = profiled(awaits, 1500)
        self.assertEqual(s["<method 'send' of 'coroutine' objects>"],
                         (1500, 0, {'outer': (1500, 0)}))

    def test_hot_before_and_after(self):
        for f, name in ((calls, 'ident'), (recurs, 'fib'), (steps, 'three'), (escapes, 'boom')):
            f(3000)
            first = profiled(f, 700)[name]
            f(3000)
            self.assertEqual(profiled(f, 700)[name], first)
            total(3000)


if __name__ == '__main__':
    unittest.main()
