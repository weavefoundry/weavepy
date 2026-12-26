"""Generators that are made, run for a few items and dropped.

A runtime can prepare a generator for its first resume as it is made,
make one from inside another generator's step, answer ``x in gen`` by
stepping the generator in place, and hand out the items of a ``yield
from`` over a list without running the body. These tests pin what must
not change when it does: values and order, return values, exceptions
and where they surface, ``finally`` blocks and finalizers, generator
state attributes, tracing, ``send``/``throw``/``close`` mixed with
iteration, and iterators that are shared or mutated on the way.
"""

import gc
import sys
import unittest

N = 300


def plain(items):
    for x in items:
        yield x


def one(x):
    yield x


def pair(a, b):
    yield a
    yield b


def empty():
    return
    yield


def scaled(xs, k):
    for x in xs:
        yield x * k


def two_stage(xs):
    for x in scaled(xs, 2):
        yield x + 1


def three_stage(xs):
    for x in two_stage(xs):
        if x % 3:
            yield x


def chain2(a, b):
    yield from a
    yield from b


def flat(xss):
    for xs in xss:
        yield from xs


def flat_then(xss, last):
    for xs in xss:
        yield from xs
    yield last


def returns(x):
    yield x
    return x + 1


def defaults(a, b=10, c=20):
    yield a
    yield b
    yield c


def star(*args):
    for a in args:
        yield a


def kw(a, *, b=2):
    yield a
    yield b


class Rec:
    __slots__ = ("v",)

    def __init__(self, v):
        self.v = v

    def val(self):
        return self.v

    def items(self):
        yield self.v
        yield self.val()

    def twice(self, k):
        yield self.v * k
        yield self.v * k * 2


class FreshFirstResume(unittest.TestCase):
    def test_one_item_loops(self):
        total = 0
        for i in range(N):
            for v in one(i):
                total += v
        self.assertEqual(total, sum(range(N)))

    def test_pairs_and_empties(self):
        out = []
        for i in range(N):
            for v in pair(i, -i):
                out.append(v)
            for v in empty():
                out.append("never")
        self.assertEqual(len(out), 2 * N)
        self.assertEqual(out[:4], [0, 0, 1, -1])
        self.assertNotIn("never", out)

    def test_argument_shapes(self):
        for i in range(N):
            self.assertEqual(list(defaults(i)), [i, 10, 20])
            self.assertEqual(list(defaults(i, 1)), [i, 1, 20])
            self.assertEqual(list(defaults(i, 1, 2)), [i, 1, 2])
            self.assertEqual(list(defaults(c=3, a=i)), [i, 10, 3])
            self.assertEqual(list(star()), [])
            self.assertEqual(list(star(i, 2)), [i, 2])
            self.assertEqual(list(kw(i)), [i, 2])
            self.assertEqual(list(kw(i, b=5)), [i, 5])

    def test_wrong_argument_counts(self):
        for i in range(N):
            with self.assertRaises(TypeError):
                one()
            with self.assertRaises(TypeError):
                one(1, 2)
            with self.assertRaises(TypeError):
                pair(1)

    def test_methods(self):
        r = Rec(3)
        for i in range(N):
            self.assertEqual(list(r.items()), [3, 3])
            self.assertEqual(list(r.twice(i)), [3 * i, 6 * i])
            self.assertEqual(list(Rec.twice(r, 2)), [6, 12])

    def test_state_attributes_of_a_new_generator(self):
        for i in range(N):
            g = pair(i, i)
            self.assertIsNone(g.gi_frame.f_back)
            self.assertFalse(g.gi_running)
            self.assertEqual(g.gi_frame.f_locals, {"a": i, "b": i})
            self.assertEqual(next(g), i)
            self.assertEqual(g.gi_frame.f_locals, {"a": i, "b": i})
            self.assertEqual(list(g), [i])
            self.assertIsNone(g.gi_frame)

    def test_names(self):
        for i in range(N):
            g = one(i)
            self.assertEqual(g.__name__, "one")
            self.assertEqual(g.__qualname__, "one")
            self.assertIs(g.gi_code, one.__code__)
            g.close()

    def test_first_send_must_be_none(self):
        for i in range(N):
            g = one(i)
            with self.assertRaises(TypeError):
                g.send(1)
            self.assertEqual(g.send(None), i)
            with self.assertRaises(StopIteration):
                g.send(2)

    def test_throw_and_close_before_the_first_resume(self):
        for i in range(N):
            g = pair(i, i)
            with self.assertRaises(KeyError):
                g.throw(KeyError("k"))
            self.assertEqual(list(g), [])
            g = pair(i, i)
            g.close()
            self.assertEqual(list(g), [])

    def test_return_value(self):
        for i in range(N):
            g = returns(i)
            self.assertEqual(next(g), i)
            try:
                next(g)
            except StopIteration as stop:
                self.assertEqual(stop.value, i + 1)
            else:
                self.fail("no StopIteration")

    def test_body_that_raises_on_its_first_resume(self):
        def boom(x):
            if x >= 0:
                raise ValueError(x)
            yield x

        for i in range(N):
            with self.assertRaises(ValueError) as cm:
                for v in boom(i):
                    self.fail("yielded")
            self.assertEqual(cm.exception.args, (i,))

    def test_body_that_raises_sometimes(self):
        def maybe(x):
            if x % 50 == 49:
                raise KeyError(x)
            yield x

        seen = 0
        raised = 0
        for i in range(N):
            try:
                for v in maybe(i):
                    seen += v
            except KeyError:
                raised += 1
        self.assertEqual(raised, N // 50)
        self.assertEqual(seen, sum(i for i in range(N) if i % 50 != 49))

    def test_finally_runs_when_the_loop_breaks(self):
        log = []

        def guarded(x):
            try:
                yield x
                yield x + 1
            finally:
                log.append(x)

        for i in range(N):
            for v in guarded(i):
                break
        gc.collect()
        self.assertEqual(log, list(range(N)))

    def test_finalizer_of_a_local(self):
        log = []

        class Loud:
            def __init__(self, tag):
                self.tag = tag

            def __del__(self):
                log.append(self.tag)

        def holds(tag):
            keep = Loud(tag)
            yield tag
            del keep
            yield tag

        for i in range(N):
            got = []
            for v in holds(i):
                got.append(len(log))
            self.assertEqual(got, [i, i + 1])
        self.assertEqual(log, list(range(N)))

    def test_generator_a_frame_walk_sees(self):
        def looks(x):
            yield sys._getframe().f_code.co_name
            yield sys._getframe(1).f_code.co_name

        for i in range(N):
            self.assertEqual(
                list(looks(i)), ["looks", "test_generator_a_frame_walk_sees"]
            )

    def test_tracing_sees_the_first_resume(self):
        events = []

        def tracer(frame, event, arg):
            if frame.f_code is one.__code__:
                events.append(event)
            return tracer

        for i in range(N):
            list(one(i))
        sys.settrace(tracer)
        try:
            for v in one(7):
                pass
        finally:
            sys.settrace(None)
        self.assertEqual(events[:2], ["call", "line"])
        self.assertIn("return", events)
        for i in range(N):
            self.assertEqual(list(one(i)), [i])

    def test_function_whose_code_is_replaced(self):
        def a(x):
            yield x

        def b(x):
            yield x
            yield x * 2

        f = a
        for i in range(N):
            self.assertEqual(list(f(i)), [i])
        f.__code__ = b.__code__
        for i in range(N):
            self.assertEqual(list(f(i)), [i, i * 2])

    def test_recursion_limit_still_raises(self):
        def deep(n):
            if n:
                yield from deep(n - 1)
            yield n

        for i in range(N):
            self.assertEqual(list(deep(3)), [0, 1, 2, 3])
        with self.assertRaises(RecursionError):
            list(deep(100000))


class Pipelines(unittest.TestCase):
    def test_two_and_three_stages(self):
        xs = [1, 2, 3]
        for i in range(N):
            self.assertEqual(list(two_stage(xs)), [3, 5, 7])
            self.assertEqual(list(three_stage(xs)), [5, 7])
            total = 0
            for v in two_stage(xs):
                total += v
            self.assertEqual(total, 15)

    def test_stage_made_with_a_wrong_call(self):
        def bad(xs):
            for x in scaled(xs):
                yield x

        for i in range(N):
            with self.assertRaises(TypeError):
                list(bad([1]))

    def test_stage_that_raises(self):
        def src(xs):
            for x in xs:
                if x == 2:
                    raise LookupError(x)
                yield x

        def stage(xs):
            for x in src(xs):
                yield x * 10

        for i in range(N):
            got = []
            with self.assertRaises(LookupError):
                for v in stage([1, 2, 3]):
                    got.append(v)
            self.assertEqual(got, [10])

    def test_stage_with_a_handler(self):
        def src(xs):
            for x in xs:
                if x == 2:
                    raise LookupError(x)
                yield x

        def stage(xs):
            try:
                for x in src(xs):
                    yield x * 10
            except LookupError:
                yield -1

        for i in range(N):
            self.assertEqual(list(stage([1, 2, 3])), [10, -1])

    def test_inner_generator_is_finalized_with_the_outer(self):
        log = []

        def src(tag):
            try:
                yield 1
                yield 2
            finally:
                log.append(tag)

        def stage(tag):
            for x in src(tag):
                yield x

        for i in range(N):
            for v in stage(i):
                break
        gc.collect()
        self.assertEqual(sorted(log), list(range(N)))

    def test_generator_made_in_a_step_and_returned(self):
        def maker(xs):
            yield plain(xs)
            yield plain(xs)

        for i in range(N):
            a, b = maker([i, i + 1])
            self.assertEqual(list(a), [i, i + 1])
            self.assertEqual(next(b), i)
            self.assertEqual(b.gi_frame.f_locals["x"], i)

    def test_method_generator_made_in_a_step(self):
        recs = [Rec(1), Rec(2)]

        def all_items(rs):
            for r in rs:
                for v in r.items():
                    yield v

        for i in range(N):
            self.assertEqual(list(all_items(recs)), [1, 1, 2, 2])


class Membership(unittest.TestCase):
    def test_found_and_missing(self):
        xs = [1, 2, 3, 4, 5]
        for i in range(N):
            self.assertTrue(3 in plain(xs))
            self.assertFalse(9 in plain(xs))
            self.assertTrue(9 not in plain(xs))
            self.assertFalse(1 not in plain(xs))
            self.assertTrue("b" in plain("abc"))
            self.assertFalse("z" in plain("abc"))
            self.assertTrue(None in plain([1, None]))
            self.assertTrue(True in plain([0, 1]))
            self.assertTrue(1 in plain([False, True]))
            self.assertFalse(2 in plain([False, True]))
            self.assertFalse("1" in plain([1, 2]))

    def test_the_generator_stops_at_the_match(self):
        for i in range(N):
            g = plain([1, 2, 3, 4])
            self.assertTrue(2 in g)
            self.assertEqual(list(g), [3, 4])
            g = plain([1, 2, 3])
            self.assertFalse(7 in g)
            self.assertEqual(list(g), [])
            self.assertFalse(1 in g)

    def test_values_that_need_python_equality(self):
        class Eq:
            calls = 0

            def __init__(self, v):
                self.v = v

            def __eq__(self, other):
                Eq.calls += 1
                return self.v == other

            __hash__ = None

        for i in range(N):
            Eq.calls = 0
            self.assertTrue(3 in plain([1, Eq(2), Eq(3), 4]))
            self.assertEqual(Eq.calls, 2)
            g = plain([1, Eq(2), 3.0, 4])
            self.assertTrue(3 in g)
            self.assertEqual(list(g), [4])
            self.assertTrue(1 in plain([1.0]))
            self.assertTrue(2 in plain([1, 2 + 0j]))
            self.assertFalse(2 in plain([[2], (2,), {2}, "2", b"2"]))

    def test_equality_that_raises(self):
        class Bad:
            def __eq__(self, other):
                raise RuntimeError("eq")

        for i in range(N):
            g = plain([1, Bad(), 3])
            with self.assertRaises(RuntimeError):
                3 in g
            self.assertEqual(list(g), [3])

    def test_generator_that_raises(self):
        def src():
            yield 1
            raise OSError("src")

        for i in range(N):
            self.assertTrue(1 in src())
            with self.assertRaises(OSError):
                2 in src()

    def test_branches_on_the_answer(self):
        hits = 0
        for i in range(N):
            if i % 7 in plain([0, 1, 2]):
                hits += 1
            if i % 7 not in plain([0, 1, 2]):
                hits += 10
        expect = sum(1 if i % 7 < 3 else 10 for i in range(N))
        self.assertEqual(hits, expect)

    def test_finally_of_a_generator_left_at_the_match(self):
        log = []

        def guarded(tag):
            try:
                yield 1
                yield 2
            finally:
                log.append(tag)

        for i in range(N):
            self.assertTrue(1 in guarded(i))
            self.assertEqual(log[-1], i)
        self.assertEqual(log, list(range(N)))

    def test_running_generator(self):
        def me():
            yield 1 in g

        for i in range(N):
            g = me()
            with self.assertRaises(ValueError):
                next(g)


class YieldFromSequences(unittest.TestCase):
    def test_values(self):
        for i in range(N):
            self.assertEqual(list(chain2([1, 2], [3])), [1, 2, 3])
            self.assertEqual(list(chain2((), (4, 5))), [4, 5])
            self.assertEqual(list(chain2(range(2), "ab")), [0, 1, "a", "b"])
            self.assertEqual(list(flat([[1, 2], [], [3], [4, 5]])), [1, 2, 3, 4, 5])
            self.assertEqual(list(flat_then([[1], [2, 3]], 9)), [1, 2, 3, 9])
            self.assertEqual(list(flat([])), [])

    def test_in_a_loop(self):
        total = 0
        for i in range(N):
            for v in flat([[i, 1], [2], [3, 4, 5]]):
                total += v
        self.assertEqual(total, sum(range(N)) + 15 * N)

    def test_next_and_send(self):
        for i in range(N):
            g = chain2([1, 2, 3], [4])
            self.assertEqual(next(g), 1)
            self.assertEqual(next(g), 2)
            self.assertEqual(g.send(None), 3)
            self.assertEqual(next(g), 4)
            with self.assertRaises(StopIteration):
                next(g)
            g = chain2([1, 2, 3], [4])
            next(g)
            with self.assertRaises(AttributeError):
                g.send("x")

    def test_list_grown_while_delegating(self):
        for i in range(N):
            xs = [1, 2]
            got = []
            for v in chain2(xs, ()):
                got.append(v)
                if len(xs) < 5:
                    xs.append(v + 10)
            self.assertEqual(got, [1, 2, 11, 12, 21])

    def test_list_shrunk_while_delegating(self):
        for i in range(N):
            xs = [1, 2, 3, 4]
            got = []
            for v in chain2(xs, ["end"]):
                got.append(v)
                if v == 2:
                    del xs[:]
            self.assertEqual(got, [1, 2, "end"])

    def test_shared_iterator(self):
        def drain(it):
            yield from it

        for i in range(N):
            it = iter([1, 2, 3, 4, 5])
            g = drain(it)
            self.assertEqual(next(g), 1)
            self.assertEqual(next(it), 2)
            self.assertEqual(next(g), 3)
            self.assertEqual(list(it), [4, 5])
            self.assertEqual(list(g), [])

    def test_state_while_delegating(self):
        for i in range(N):
            g = chain2([1, 2, 3], [4])
            next(g)
            next(g)
            self.assertIsNotNone(g.gi_yieldfrom)
            self.assertEqual(g.gi_frame.f_locals, {"a": [1, 2, 3], "b": [4]})
            self.assertEqual(next(g), 3)
            self.assertEqual(next(g), 4)
            self.assertEqual(list(g), [])

    def test_throw_and_close_while_delegating(self):
        log = []

        def guarded(xs):
            try:
                yield from xs
            except KeyError:
                yield "caught"
            finally:
                log.append(len(xs))

        for i in range(N):
            g = guarded([1, 2, 3])
            self.assertEqual(next(g), 1)
            self.assertEqual(next(g), 2)
            self.assertEqual(g.throw(KeyError("k")), "caught")
            g.close()
            g = guarded([1, 2])
            next(g)
            next(g)
            g.close()
        self.assertEqual(log, [3, 2] * N)

    def test_plain_yield_after_a_delegation(self):
        def body(xs):
            n = 0
            for x in xs:
                yield from x
                n += 1
                yield -n

        for i in range(N):
            self.assertEqual(list(body([[1, 2], [], [3]])), [1, 2, -1, -2, 3, -3])

    def test_sent_values_after_a_delegation(self):
        def body(xs):
            yield from xs
            got = yield "ready"
            yield got

        for i in range(N):
            g = body([1, 2])
            self.assertEqual([next(g), next(g), next(g)], [1, 2, "ready"])
            self.assertEqual(g.send(i), i)

    def test_nested_in_a_pipeline(self):
        def stage(xss):
            for x in flat(xss):
                yield x * 2

        for i in range(N):
            self.assertEqual(list(stage([[1, 2], [3]])), [2, 4, 6])
            self.assertEqual(sum(stage([[1, 2], [3]])), 12)
            self.assertTrue(4 in stage([[1, 2], [3]]))

    def test_tracing_while_delegating(self):
        lines = []

        def tracer(frame, event, arg):
            if frame.f_code is chain2.__code__:
                lines.append(event)
            return tracer

        for i in range(N):
            list(chain2([1, 2], [3]))
        g = chain2([1, 2, 3], [4])
        next(g)
        next(g)
        sys.settrace(tracer)
        try:
            self.assertEqual(next(g), 3)
            self.assertEqual(next(g), 4)
        finally:
            sys.settrace(None)
        self.assertIn("line", lines)
        self.assertEqual(list(g), [])


if __name__ == "__main__":
    unittest.main()
