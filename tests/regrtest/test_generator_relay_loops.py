"""Generators that pass another generator's items on with a loop.

``for x in inner: yield x`` is the relay a body writes when it doesn't use
``yield from``: a tree's ``__iter__`` walking its children, a wrapper around
a source, a flattening loop.  Each item passes through every level's loop,
which binds its name, and each level is running while the one below it is.
The tests run each shape long enough for every tier to take it, and check
what the levels can observe: the loop's name, the generators' states, what
happens at an inner generator's end, raise or return, ``close``, ``throw``
and ``send`` on an outer level, tracing, and when the items are released.
"""

import gc
import inspect
import sys
import unittest
import weakref

ROUNDS = 400


def relay(source):
    for x in source:
        yield x


def relay_between(source):
    yield "first"
    for x in source:
        yield x
    yield "last"


def relay_then_name(source):
    x = None
    for x in source:
        yield x
    yield ("after", x)


def relay_else(source):
    for x in source:
        yield x
    else:
        yield "else"


def count_to(n):
    for i in range(n):
        yield i


def helper(i):
    try:
        return i * 2
    except TypeError:
        return 0


def calls_in_body(n):
    for i in range(n):
        yield helper(i)


class Node:
    def __init__(self, value, left=None, right=None):
        self.value = value
        self.left = left
        self.right = right

    def __iter__(self):
        if self.left is not None:
            for x in self.left:
                yield x
        yield self.value
        if self.right is not None:
            for x in self.right:
                yield x


class CallingNode(Node):
    def own(self):
        try:
            return self.value + 0
        except TypeError:
            return None

    def __iter__(self):
        if self.left is not None:
            for x in self.left:
                yield x
        yield self.own()
        if self.right is not None:
            for x in self.right:
                yield x


class ListNode:
    """Children in a list, leaves' values in another: both loops relay."""

    def __init__(self, values, children=()):
        self.values = values
        self.children = list(children)

    def __iter__(self):
        for child in self.children:
            for x in child:
                yield x
        for v in self.values:
            yield v


def build(cls, lo, hi):
    if lo > hi:
        return None
    mid = (lo + hi) // 2
    return cls(mid, build(cls, lo, mid - 1), build(cls, mid + 1, hi))


def walk(node):
    if node.left is not None:
        for x in walk(node.left):
            yield x
    yield node.value
    if node.right is not None:
        for x in walk(node.right):
            yield x


def flatten(rows):
    for row in rows:
        for x in relay(row):
            yield x


def nest(source, depth, wrap=relay):
    for _ in range(depth):
        source = wrap(source)
    return source


def named_after(items, depth):
    """What `depth` levels of `relay_then_name` make of `items`."""
    items = list(items)
    for _ in range(depth):
        items.append(("after", items[-1] if items else None))
    return items


class Trees(unittest.TestCase):
    def test_tree_through_dunder_iter(self):
        tree = build(Node, 0, 62)
        want = list(range(63))
        for _ in range(ROUNDS):
            self.assertEqual(list(tree), want)

    def test_tree_in_a_for_loop(self):
        tree = build(Node, 0, 30)
        for _ in range(ROUNDS):
            total = 0
            for v in tree:
                total += v
            self.assertEqual(total, sum(range(31)))

    def test_tree_through_a_function(self):
        tree = build(Node, 0, 62)
        want = list(range(63))
        for _ in range(ROUNDS):
            self.assertEqual(list(walk(tree)), want)

    def test_tree_whose_nodes_call(self):
        tree = build(CallingNode, 0, 62)
        want = list(range(63))
        for _ in range(ROUNDS):
            self.assertEqual(list(tree), want)

    def test_tree_of_both_kinds_of_node(self):
        left = build(CallingNode, 0, 14)
        right = build(Node, 16, 30)
        tree = Node(15, left, right)
        other = CallingNode(15, build(Node, 0, 14), build(CallingNode, 16, 30))
        want = list(range(31))
        for _ in range(ROUNDS):
            self.assertEqual(list(tree), want)
            self.assertEqual(list(other), want)

    def test_children_and_values_in_lists(self):
        leaves = [ListNode([i, i + 1]) for i in range(0, 8, 2)]
        mid = [ListNode([100 + i], leaves[i : i + 2]) for i in (0, 2)]
        root = ListNode([1000], mid)
        want = [0, 1, 2, 3, 100, 4, 5, 6, 7, 102, 1000]
        for _ in range(ROUNDS):
            self.assertEqual(list(root), want)

    def test_deep_tree(self):
        node = None
        for i in range(40):
            node = Node(i, node, None)
        want = list(range(40))
        for _ in range(60):
            self.assertEqual(list(node), want)

    def test_iter_of_a_node_is_a_generator(self):
        tree = build(Node, 0, 2)
        for _ in range(ROUNDS):
            it = iter(tree)
            self.assertEqual(type(it).__name__, "generator")
            self.assertEqual(next(it), 0)
            self.assertEqual(it.gi_code.co_name, "__iter__")

    def test_subclass_and_instance_dunder_iter(self):
        class Twice(Node):
            def __iter__(self):
                for x in Node.__iter__(self):
                    yield x
                    yield x

        class Plain(Node):
            def __iter__(self):
                return iter([self.value])

        def outer(node):
            for x in node:
                yield x

        def twice(node):
            if node is None:
                return []
            inner = twice(node.left) + [node.value] + twice(node.right)
            return [v for v in inner for _ in "ab"]

        tree = build(Twice, 0, 6)
        want = twice(tree)
        shadowed = build(Node, 0, 2)
        shadowed.__iter__ = lambda: iter(["not looked up"])
        for _ in range(ROUNDS):
            self.assertEqual(list(outer(tree)), want)
            self.assertEqual(list(outer(Plain(7))), [7])
            self.assertEqual(list(outer(shadowed)), [0, 1, 2])


class Chains(unittest.TestCase):
    def test_levels(self):
        for depth in (1, 2, 3, 6, 8, 9, 12, 20):
            for _ in range(60):
                self.assertEqual(list(nest(count_to(8), depth)), list(range(8)))

    def test_levels_with_more_in_the_body(self):
        for depth in (1, 2, 3, 9):
            want = ["first"] * depth + list(range(5)) + ["last"] * depth
            for _ in range(100):
                got = list(nest(count_to(5), depth, relay_between))
                self.assertEqual(got, want)

    def test_mixed_levels(self):
        for _ in range(ROUNDS):
            g = relay(relay_between(relay(relay_else(count_to(3)))))
            self.assertEqual(list(g), ["first", 0, 1, 2, "else", "last"])

    def test_over_a_body_that_calls(self):
        want = [helper(i) for i in range(8)]
        for depth in (1, 2, 3, 9):
            for _ in range(150):
                self.assertEqual(list(nest(calls_in_body(8), depth)), want)
                got = list(nest(calls_in_body(8), depth, relay_then_name))
                self.assertEqual(got, named_after(want, depth))

    def test_over_other_iterables(self):
        class Counter:
            def __init__(self, n):
                self.i, self.n = 0, n

            def __iter__(self):
                return self

            def __next__(self):
                if self.i >= self.n:
                    raise StopIteration
                self.i += 1
                return self.i

        for _ in range(ROUNDS):
            self.assertEqual(list(relay_between([1, 2])), ["first", 1, 2, "last"])
            self.assertEqual(list(relay_between(range(3))), ["first", 0, 1, 2, "last"])
            self.assertEqual(list(relay_between("ab")), ["first", "a", "b", "last"])
            self.assertEqual(list(relay_between({1: 2})), ["first", 1, "last"])
            self.assertEqual(list(relay_between(Counter(2))), ["first", 1, 2, "last"])
            self.assertEqual(list(relay_between(count_to(2))), ["first", 0, 1, "last"])
            self.assertEqual(list(relay(relay_between(iter((7,))))), ["first", 7, "last"])

    def test_generators_after_many_lists(self):
        # A loop that mostly relays lists still relays a generator right.
        for i in range(ROUNDS):
            self.assertEqual(list(relay_between([i, i])), ["first", i, i, "last"])
        for _ in range(ROUNDS):
            self.assertEqual(list(relay_between(count_to(3))), ["first", 0, 1, 2, "last"])
            self.assertEqual(list(relay(relay_between(count_to(1)))), ["first", 0, "last"])

    def test_flattening(self):
        rows = [[1, 2, 3], [], [4], [5, 6]]
        for _ in range(ROUNDS):
            self.assertEqual(list(flatten(rows)), [1, 2, 3, 4, 5, 6])
            self.assertEqual(list(relay(flatten(rows))), [1, 2, 3, 4, 5, 6])
            self.assertEqual(
                list(flatten([count_to(2), calls_in_body(2), [9]])), [0, 1, 0, 2, 9]
            )

    def test_shared_inner_generator(self):
        for _ in range(ROUNDS):
            inner = count_to(6)
            a, b = relay(inner), relay_between(inner)
            got = [next(a), next(b), next(b), next(a), next(b)]
            self.assertEqual(got, [0, "first", 1, 2, 3])
            self.assertEqual(list(a), [4, 5])
            self.assertEqual(list(b), ["last"])

    def test_stepped_with_next(self):
        for _ in range(ROUNDS):
            g = nest(count_to(3), 3)
            self.assertEqual([next(g), next(g), next(g)], [0, 1, 2])
            self.assertRaises(StopIteration, next, g)
            self.assertRaises(StopIteration, next, g)

    def test_under_adapters(self):
        for _ in range(ROUNDS):
            self.assertEqual(list(enumerate(nest(count_to(3), 2))), [(0, 0), (1, 1), (2, 2)])
            self.assertEqual(list(zip(nest(count_to(3), 2), "abc")), [(0, "a"), (1, "b"), (2, "c")])
            self.assertEqual(sum(nest(count_to(10), 3)), 45)
            self.assertEqual(list(map(str, relay_between(count_to(1)))), ["first", "0", "last"])
            self.assertIn(4, nest(count_to(6), 2))


class WhatTheLevelsSee(unittest.TestCase):
    def test_the_loop_name_after_the_loop(self):
        for depth in (1, 2, 4, 9):
            for _ in range(100):
                got = list(nest(count_to(4), depth, relay_then_name))
                self.assertEqual(got, named_after(range(4), depth))

    def test_the_loop_name_of_an_empty_source(self):
        for _ in range(ROUNDS):
            self.assertEqual(list(relay_then_name(count_to(0))), named_after([], 1))
            got = list(relay_then_name(relay_then_name(count_to(0))))
            self.assertEqual(got, named_after([], 2))

    def test_frame_locals_of_each_level(self):
        for rounds in range(40):
            inner = count_to(50)
            mid = relay(inner)
            top = relay_between(mid)
            self.assertEqual(next(top), "first")
            for want in range(30):
                self.assertEqual(next(top), want)
            # Looking at the frames mustn't change what follows.
            self.assertEqual(mid.gi_frame.f_locals["x"], 29)
            self.assertEqual(top.gi_frame.f_locals["x"], 29)
            self.assertEqual(inner.gi_frame.f_locals["i"], 29)
            self.assertEqual(next(top), 30)
            self.assertEqual(mid.gi_frame.f_locals["x"], 30)
            self.assertEqual(top.gi_frame.f_locals["x"], 30)
            self.assertEqual(list(top), list(range(31, 50)) + ["last"])

    def test_outer_levels_run_while_the_inner_one_does(self):
        levels = []

        def inner():
            for _ in range(6):
                yield [g.gi_running for g in levels]

        def reads(g):
            return g.gi_running

        def inner_calling():
            for _ in range(6):
                yield [reads(g) for g in levels]

        for body in (inner, inner_calling):
            for _ in range(200):
                levels.clear()
                a = body()
                b = relay(a)
                c = relay_between(b)
                levels.extend((a, b, c))
                self.assertEqual(next(c), "first")
                for _ in range(6):
                    self.assertEqual(next(c), [True, True, True])
                self.assertEqual([g.gi_running for g in levels], [False] * 3)
                self.assertEqual(next(c), "last")

    def test_an_inner_body_resuming_an_outer_level(self):
        levels = []

        def inner():
            for i in range(4):
                try:
                    next(levels[-1])
                except ValueError as e:
                    yield (i, str(e))

        for _ in range(200):
            levels.clear()
            a = inner()
            b = relay(a)
            c = relay_between(b)
            levels.extend((a, b, c))
            self.assertEqual(next(c), "first")
            for i in range(4):
                self.assertEqual(next(c), (i, "generator already executing"))
            self.assertEqual(next(c), "last")

    def test_a_level_relaying_itself(self):
        box = []

        def source():
            yield 1
            for x in box[0]:
                yield x

        for _ in range(200):
            box.clear()
            g = relay(source())
            box.append(g)
            self.assertEqual(next(g), 1)
            with self.assertRaises(ValueError) as cm:
                next(g)
            self.assertEqual(str(cm.exception), "generator already executing")
            self.assertRaises(StopIteration, next, g)

    def test_items_are_released_as_the_names_move_on(self):
        class Item:
            pass

        def items(n):
            for _ in range(n):
                yield Item()

        for depth in (1, 3, 9):
            for _ in range(40):
                g = nest(items(5), depth, relay_between)
                for _ in range(depth):
                    self.assertEqual(next(g), "first")
                refs = []
                for _ in range(5):
                    refs.append(weakref.ref(next(g)))
                    # Each level's name holds the newest item, nothing an
                    # older one.
                    self.assertIsNotNone(refs[-1]())
                    self.assertTrue(all(r() is None for r in refs[:-1]))
                self.assertEqual(next(g), "last")
                self.assertIsNotNone(refs[-1]())
                del g
                gc.collect()
                self.assertIsNone(refs[-1]())


class EndsAndRaises(unittest.TestCase):
    def test_returned_value_is_dropped(self):
        def returns(n):
            for i in range(n):
                yield i
            return "kept nowhere"

        for _ in range(ROUNDS):
            self.assertEqual(list(nest(returns(3), 3)), [0, 1, 2])
            self.assertEqual(
                list(relay_between(relay_else(returns(1)))), ["first", 0, "else", "last"]
            )

    def test_inner_raise_passes_every_level(self):
        def raises(n):
            for i in range(n):
                yield i
            raise KeyError("inner")

        def frames(tb):
            names = []
            while tb is not None:
                names.append(tb.tb_frame.f_code.co_name)
                tb = tb.tb_next
            return names

        for depth in (1, 2, 3, 9):
            for _ in range(60):
                g = nest(raises(3), depth)
                got = []
                names = None
                try:
                    for x in g:
                        got.append(x)
                except KeyError as e:
                    names = frames(e.__traceback__)
                self.assertEqual(got, [0, 1, 2])
                self.assertEqual(names[-depth - 1 :], ["relay"] * depth + ["raises"])
                self.assertRaises(StopIteration, next, g)

    def test_inner_raise_caught_by_a_level(self):
        def raises():
            yield 1
            raise KeyError("inner")

        def catching(source):
            try:
                for x in source:
                    yield x
            except KeyError:
                yield "caught"

        for _ in range(ROUNDS):
            self.assertEqual(list(relay(catching(relay(raises())))), [1, "caught"])

    def test_stop_iteration_raised_inside(self):
        def raises():
            yield 1
            raise StopIteration

        for _ in range(100):
            g = relay(relay(raises()))
            self.assertEqual(next(g), 1)
            self.assertRaises(RuntimeError, next, g)

    def test_close_reaches_the_outer_level_first(self):
        log = []

        def source():
            try:
                for i in range(10):
                    yield i
            finally:
                log.append("source")

        def level(inner, name):
            try:
                for x in inner:
                    yield x
            finally:
                log.append(name)

        def plain_level(inner):
            for x in inner:
                yield x

        for _ in range(200):
            log.clear()
            g = level(plain_level(level(source(), "low")), "high")
            self.assertEqual([next(g), next(g), next(g)], [0, 1, 2])
            g.close()
            # The outer level's frame goes first; what it held follows.
            self.assertEqual(log[0], "high")
            del g
            gc.collect()
            self.assertEqual(sorted(log), ["high", "low", "source"])

    def test_throw_lands_in_the_outer_level(self):
        seen = []

        def source():
            try:
                for i in range(10):
                    yield i
            except KeyError:
                seen.append("source saw it")
                raise

        def answering(inner):
            for x in inner:
                try:
                    yield x
                except KeyError:
                    yield "answered"

        for _ in range(200):
            g = relay(source())
            self.assertEqual([next(g), next(g)], [0, 1])
            self.assertRaises(KeyError, g.throw, KeyError("outer"))
            self.assertRaises(StopIteration, next, g)
            h = relay(answering(relay(source())))
            self.assertEqual([next(h), next(h)], [0, 1])
            self.assertRaises(KeyError, h.throw, KeyError("outer"))
        self.assertEqual(seen, [])

    def test_send_is_the_same_as_next(self):
        for _ in range(ROUNDS):
            g = nest(count_to(4), 3)
            self.assertEqual(next(g), 0)
            self.assertEqual(g.send("dropped"), 1)
            self.assertEqual(g.send(None), 2)
            self.assertEqual(next(g), 3)
            self.assertRaises(StopIteration, g.send, "dropped")

    def test_abandoned_partway(self):
        log = []

        def source():
            try:
                for i in range(10):
                    yield i
            finally:
                log.append("done")

        for _ in range(ROUNDS):
            for x in nest(source(), 3):
                if x == 4:
                    break
        gc.collect()
        self.assertEqual(log, ["done"] * ROUNDS)

    def test_runaway_recursion(self):
        def forever(n):
            for x in forever(n + 1):
                yield x

        for _ in range(3):
            self.assertRaises(RecursionError, next, forever(0))


class Watched(unittest.TestCase):
    def test_tracing_sees_every_level_resume(self):
        def run():
            calls = []

            def tracer(frame, event, arg):
                if event == "call":
                    calls.append(frame.f_code.co_name)
                return None

            g = nest(count_to(3), 3, relay_between)
            # Warm, untraced.
            self.assertEqual([next(g) for _ in range(3)], ["first"] * 3)
            self.assertEqual(next(g), 0)
            old = sys.gettrace()
            sys.settrace(tracer)
            try:
                rest = list(g)
            finally:
                sys.settrace(old)
            return rest, calls

        want = None
        for _ in range(60):
            rest, calls = run()
            self.assertEqual(rest, [1, 2, "last", "last", "last"])
            if want is None:
                want = calls
            self.assertEqual(calls, want)
        # Two items through three levels and the source, the source's end,
        # then each level's own last yield and end.
        self.assertEqual(want.count("count_to"), 3)
        self.assertEqual(want.count("relay_between"), 3 * 2 + 3 + 2 + 1 + 3)

    def test_profile_does_not_change_results(self):
        events = []

        def profiler(frame, event, arg):
            events.append(event)

        tree = build(Node, 0, 14)
        for _ in range(ROUNDS):
            list(tree)
        sys.setprofile(profiler)
        try:
            got = list(tree)
        finally:
            sys.setprofile(None)
        self.assertEqual(got, list(range(15)))
        self.assertIn("call", events)
        self.assertEqual(list(tree), list(range(15)))


class JustStarted(unittest.TestCase):
    def test_a_refused_first_send_leaves_it_unstarted(self):
        makers = [
            (lambda: count_to(3), 1),
            (lambda: relay(count_to(3)), 1),
            (lambda: nest(count_to(3), 3), 1),
            (lambda: (i for i in range(3)), 1),
            (lambda: calls_in_body(3), 2),
        ]
        for make, second in makers:
            for _ in range(60):
                g = make()
                for _ in range(3):
                    with self.assertRaises(TypeError) as cm:
                        g.send(5)
                    self.assertIn("just-started generator", str(cm.exception))
                    self.assertEqual(inspect.getgeneratorstate(g), "GEN_CREATED")
                    self.assertFalse(g.gi_suspended)
                self.assertEqual(next(g), 0)
                self.assertEqual(inspect.getgeneratorstate(g), "GEN_SUSPENDED")
                self.assertEqual(g.send(5), second)

    def test_a_refused_first_send_to_a_coroutine(self):
        async def answer():
            return 7

        for _ in range(60):
            c = answer()
            for _ in range(2):
                with self.assertRaises(TypeError) as cm:
                    c.send(5)
                self.assertIn("just-started coroutine", str(cm.exception))
                self.assertEqual(inspect.getcoroutinestate(c), "CORO_CREATED")
            with self.assertRaises(StopIteration) as cm:
                c.send(None)
            self.assertEqual(cm.exception.value, 7)


class Shapes(unittest.TestCase):
    """Every mix of the level kinds over every kind of source, against a
    list built without generators."""

    def test_all_mixes(self):
        def source_plain(n):
            for i in range(n):
                yield i

        def source_calls(n):
            for i in range(n):
                yield helper(i)

        def source_two_loops(n):
            for i in range(n):
                yield i
            for i in range(n):
                yield -i

        sources = [
            (source_plain, lambda n: list(range(n))),
            (source_calls, lambda n: [helper(i) for i in range(n)]),
            (source_two_loops, lambda n: list(range(n)) + [-i for i in range(n)]),
            (lambda n: list(range(n)), lambda n: list(range(n))),
        ]
        levels = [
            (relay, lambda xs: xs),
            (relay_between, lambda xs: ["first"] + xs + ["last"]),
            (relay_else, lambda xs: xs + ["else"]),
            (relay_then_name, lambda xs: xs + [("after", xs[-1] if xs else None)]),
        ]
        for rounds in range(12):
            for make, want_of in sources:
                for n in (0, 1, 5):
                    for a, wa in levels:
                        for b, wb in levels:
                            for c, wc in levels:
                                got = list(c(b(a(make(n)))))
                                self.assertEqual(got, wc(wb(wa(want_of(n)))))


if __name__ == "__main__":
    unittest.main()
