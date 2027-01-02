"""A generator stepped many times in a row by a compiled loop, next() or
send(), then looked at, closed, thrown into, traced, re-entered or moved on
by something else between two steps: each step sees what changed."""
import gc
import sys
import unittest

WARM = 400


def walk(t):
    for x in t:
        yield x


def count(k):
    i = 0
    while i < k:
        yield i
        i += 1


def inc(x):
    return x + 1


def calls(t):
    for x in t:
        yield inc(x)


def two(t):
    for x in t:
        yield x
        yield -x


def total():
    t = 0
    while True:
        x = yield t
        t += x


def guarded(t, log):
    try:
        for x in t:
            yield x
    except ValueError as e:
        log.append(str(e))
        yield "caught"
    finally:
        log.append("done")


def drain(g, n):
    out = []
    for x in g:
        out.append(x)
        if len(out) == n:
            break
    return out


def makers(n):
    seq = list(range(n))
    return [
        lambda: walk(seq),
        lambda: walk(tuple(seq)),
        lambda: walk(range(n)),
        lambda: count(n),
        lambda: calls(range(-1, n - 1)),
        lambda: walk(dict.fromkeys(seq)),
    ]


class Interrupted(unittest.TestCase):
    def setUp(self):
        for _ in range(30):
            for make in makers(WARM):
                self.assertEqual(sum(make()), WARM * (WARM - 1) // 2)
                t = 0
                for x in make():
                    t += x
                self.assertEqual(t, WARM * (WARM - 1) // 2)

    def test_plain_steps(self):
        for make in makers(WARM):
            self.assertEqual(drain(make(), -1), list(range(WARM)))
            g = make()
            self.assertEqual([next(g) for _ in range(WARM)], list(range(WARM)))
            self.assertRaises(StopIteration, next, g)
            self.assertRaises(StopIteration, next, g)

    def test_split_between_consumers(self):
        for make in makers(WARM):
            g = make()
            got = drain(g, 50)
            got += [next(g) for _ in range(50)]
            got += drain(g, 100)
            got.append(g.send(None))
            got += list(g)
            self.assertEqual(got, list(range(WARM)))

    def test_two_yields(self):
        for _ in range(5):
            want = [s * x for x in range(WARM) for s in (1, -1)]
            self.assertEqual(drain(two(range(WARM)), -1), want)
            g = two(range(WARM))
            self.assertEqual(drain(g, 101) + drain(g, -1), want)

    def test_frame_between_steps(self):
        for make in makers(WARM):
            g = make()
            for k in range(0, WARM - 5, 5):
                self.assertEqual(drain(g, 5), list(range(k, k + 5)))
                frame = g.gi_frame
                self.assertIs(frame.f_code, g.gi_code)
                self.assertIs(g.gi_frame, frame)
                values = set(map(str, frame.f_locals.values()))
                self.assertTrue({str(k + 4), str(k + 3)} & values)
                self.assertFalse(g.gi_running)
                del frame

    def test_locals_written_between_steps(self):
        g = count(10 ** 9)
        self.assertEqual(drain(g, 100), list(range(100)))
        g.gi_frame.f_locals["i"] = 5000
        self.assertEqual(drain(g, 3), [5001, 5002, 5003])
        self.assertEqual(drain(g, 100), list(range(5004, 5104)))
        g.gi_frame.f_locals["k"] = 0
        self.assertEqual(drain(g, 3), [])

    def test_close_between_steps(self):
        for make in makers(WARM):
            g = make()
            drain(g, 60)
            g.close()
            self.assertIsNone(g.gi_frame)
            self.assertEqual(drain(g, -1), [])
            self.assertRaises(StopIteration, next, g)

    def test_throw_between_steps(self):
        for make in makers(WARM):
            g = make()
            drain(g, 60)
            with self.assertRaises(KeyError):
                g.throw(KeyError("x"))
            self.assertEqual(drain(g, -1), [])
        for _ in range(40):
            log = []
            g = guarded(range(WARM), log)
            self.assertEqual(drain(g, 60), list(range(60)))
            self.assertEqual(g.throw(ValueError("v")), "caught")
            self.assertEqual(log, ["v"])
            self.assertEqual(drain(g, -1), [])
            self.assertEqual(log, ["v", "done"])

    def test_trace_between_steps(self):
        for make in makers(WARM):
            g = make()
            self.assertEqual(drain(g, 60), list(range(60)))
            lines = []

            def tracer(frame, event, arg):
                if frame.f_code is g.gi_code:
                    lines.append(event)
                return tracer

            sys.settrace(tracer)
            try:
                got = [next(g), next(g)]
            finally:
                sys.settrace(None)
            self.assertEqual(got, [60, 61])
            self.assertIn("call", lines)
            self.assertIn("return", lines)
            self.assertEqual(drain(g, 60), list(range(62, 122)))

    def test_collect_between_steps(self):
        for make in makers(WARM):
            g = make()
            out = []
            for x in g:
                out.append(x)
                if x % 50 == 7:
                    gc.collect()
            self.assertEqual(out, list(range(WARM)))

    def test_send(self):
        for _ in range(30):
            g = total()
            next(g)
            send = g.send
            want = 0
            for x in range(WARM):
                want += x
                self.assertEqual(send(x), want)
            self.assertEqual(g.send(2 ** 70), want + 2 ** 70)
            with self.assertRaises(TypeError):
                g.send("x")
            with self.assertRaises(StopIteration):
                g.send(1)

    def test_send_then_loop(self):
        def echo():
            x = None
            while True:
                x = yield x

        g = echo()
        next(g)
        for k in range(WARM):
            self.assertEqual(g.send(k), k)
            if k % 9 == 0:
                self.assertIsNone(next(g))
                self.assertEqual(drain(g, 3), [None] * 3)

    def test_re_entered(self):
        def again(t):
            for x in t:
                if x == limit:
                    next(g)
                yield x

        for limit in (3, 100, 101):
            g = again(range(WARM))
            with self.assertRaisesRegex(ValueError, "already executing"):
                drain(g, -1)
            self.assertEqual(drain(g, -1), [])

    def test_looks_at_itself(self):
        def selfish(t):
            for x in t:
                seen.append(g.gi_running)
                if x % 7 == 0:
                    seen.append(g.gi_frame.f_lineno > 0)
                yield x

        for _ in range(3):
            seen = []
            g = selfish(range(WARM))
            self.assertEqual(drain(g, -1), list(range(WARM)))
            self.assertEqual(set(seen), {True})

    def test_raises(self):
        def bad(t, k):
            for x in t:
                yield 10 // (k - x)

        for k in (0, 1, 60, 61):
            g = bad(range(WARM), k)
            names = []
            try:
                drain(g, -1)
            except ZeroDivisionError as e:
                tb = e.__traceback__
                while tb is not None:
                    names.append(tb.tb_frame.f_code.co_name)
                    tb = tb.tb_next
            self.assertEqual(names[-2:], ["drain", "bad"])
            self.assertEqual(drain(g, -1), [])

    def test_sequence_changes(self):
        xs = list(range(100))
        g = walk(xs)
        self.assertEqual(drain(g, 99), list(range(99)))
        xs.extend([100, 101])
        self.assertEqual(drain(g, -1), [99, 100, 101])
        xs.append(102)
        self.assertEqual(drain(g, -1), [])
        xs = list(range(100))
        g = walk(xs)
        drain(g, 50)
        del xs[20:]
        self.assertEqual(drain(g, -1), [])
        d = dict.fromkeys(range(100))
        g = walk(d)
        drain(g, 50)
        d[1000] = 1
        with self.assertRaisesRegex(RuntimeError, "changed size"):
            drain(g, -1)

    def test_recursion_limit(self):
        def deep(n, g):
            if n:
                return deep(n - 1, g)
            return [next(g) for _ in range(3)]

        for make in makers(WARM):
            g = make()
            drain(g, 60)
            self.assertEqual(deep(50, g), [60, 61, 62])

    def test_displaced_items(self):
        log = []

        class Item:
            def __init__(self, n):
                self.n = n

            def __del__(self):
                log.append(-self.n)

        def made(n):
            for i in range(1, n):
                x = Item(i)
                yield i

        for _ in range(3):
            del log[:]
            for i in made(WARM):
                log.append(i)
            want = [1]
            for i in range(2, WARM):
                want += [-(i - 1), i]
            want.append(-(WARM - 1))
            self.assertEqual(log, want)

    def test_held_by_a_cycle(self):
        import weakref

        class Box:
            pass

        def own(box):
            i = 0
            while True:
                yield i
                i += 1

        refs = []
        for _ in range(20):
            b = Box()
            b.g = own(b)
            drain(b.g, 60)
            refs.append(weakref.ref(b))
            del b
        gc.collect()
        self.assertEqual([r for r in refs if r() is not None], [])


if __name__ == "__main__":
    unittest.main()
