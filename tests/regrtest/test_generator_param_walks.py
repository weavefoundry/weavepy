"""Generators whose body walks a parameter (`for x in t: yield x`),
consumed by compiled loops, `next()` and `list()`: lists, tuples and
ranges (ascending, descending, empty, huge), a list that grows or
shrinks while walked, other iterables (dicts, strings, generators, a
list subclass), `send()` and `throw()` before the first step, `close()`,
the frame's locals and line, and tracing turned on partway. Each matches
CPython."""
import sys
import unittest

ROUNDS = 400


def walk(t):
    for x in t:
        yield x


def walk_fused(t):
    for item in t:
        yield item


def collect(seq):
    out = []
    for v in walk(seq):
        out.append(v)
    return out


def hot(seq):
    r = None
    for _ in range(ROUNDS):
        r = collect(seq)
    return r


class MyList(list):
    pass


class ParamWalks(unittest.TestCase):
    def test_sequences(self):
        cases = [
            [1, "a", None, (2,)],
            (1, 2.5, "x"),
            range(5),
            range(10, 0, -3),
            range(0),
            (),
            [],
            range(2**62, 2**62 + 3),
            range(-5, 5, 4),
        ]
        for seq in cases:
            self.assertEqual(hot(seq), list(seq))

    def test_other_iterables(self):
        cases = [
            {"a": 1, "b": 2},
            "hello",
            MyList([3, 4]),
            {5, 6},
            b"ab",
        ]
        for seq in cases:
            self.assertEqual(collect(seq), list(seq))
        self.assertEqual(collect(iter([7, 8])), [7, 8])
        self.assertEqual(collect(walk([1, 2])), [1, 2])

    def test_list_changes_while_walked(self):
        for _ in range(ROUNDS):
            xs = [1, 2, 3]
            out = []
            for v in walk(xs):
                out.append(v)
                if v == 1:
                    xs.append(4)
                if v == 3:
                    del xs[0]
            self.assertEqual(out, [1, 2, 3])
            xs = [1, 2]
            g = walk(xs)
            self.assertEqual(next(g), 1)
            xs.clear()
            self.assertEqual(list(g), [])
            xs.append(9)
            self.assertEqual(list(g), [])

    def test_iterator_made_at_first_step(self):
        for _ in range(ROUNDS):
            xs = [1, 2]
            g = walk(xs)
            xs.append(3)
            self.assertEqual(list(g), [1, 2, 3])

    def test_send_throw_close_fresh(self):
        for _ in range(ROUNDS):
            g = walk([1, 2])
            with self.assertRaises(TypeError):
                g.send(5)
            self.assertEqual(next(g), 1)
            self.assertEqual(g.send(7), 2)
            g = walk((1, 2))
            with self.assertRaises(KeyError):
                g.throw(KeyError("k"))
            self.assertEqual(list(g), [])
            g = walk(range(3))
            g.close()
            self.assertEqual(list(g), [])

    def test_frame_state(self):
        for _ in range(ROUNDS):
            g = walk_fused(("a", "b"))
            self.assertIsNone(g.gi_frame.f_locals.get("item"))
            self.assertEqual(next(g), "a")
            self.assertEqual(g.gi_frame.f_locals["item"], "a")
            self.assertEqual(g.gi_frame.f_locals["t"], ("a", "b"))
            self.assertEqual(
                g.gi_frame.f_lineno, walk_fused.__code__.co_firstlineno + 2
            )
            self.assertFalse(g.gi_running)
            self.assertEqual(next(g), "b")
            with self.assertRaises(StopIteration):
                next(g)
            self.assertIsNone(g.gi_frame)

    def test_tracing_partway(self):
        hot([1, 2])
        events = []

        def tracer(frame, event, arg):
            if frame.f_code is walk.__code__:
                events.append(event)
            return tracer

        old = sys.gettrace()
        sys.settrace(tracer)
        try:
            out = collect((1, 2))
        finally:
            sys.settrace(old)
        self.assertEqual(out, [1, 2])
        self.assertEqual(events.count("call"), 3)
        self.assertIn("line", events)

    def test_items_outlive_the_walk(self):
        class Box:
            pass

        for _ in range(ROUNDS):
            items = [Box(), Box()]
            got = list(walk(tuple(items)))
            self.assertIs(got[0], items[0])
            self.assertIs(got[1], items[1])


if __name__ == "__main__":
    unittest.main()
