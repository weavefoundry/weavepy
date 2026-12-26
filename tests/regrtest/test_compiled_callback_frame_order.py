"""The frame stack seen from a compiled callback of a native loop.

A function with a loop is compiled after a few calls and then entered
directly from `map`, `sorted`, `max` and the like, with no frame of its
own until something looks. Its caller may still be waiting to be put on
the frame stack at that point. These tests pin what a look finds once
the callback is compiled: `sys._getframe()` is the callback's own frame,
its `f_back` is the caller, the locals are the callback's, and the
caller's frame is still the caller's afterwards.
"""

import functools
import sys
import traceback
import unittest

ROUNDS = 300


def own_frame(v, off=1):
    t = 0
    for k in range(3):
        t += v + off
    f = sys._getframe()
    return f.f_code.co_name, sorted(f.f_locals), f.f_back.f_code.co_name


def own_frame_kwonly(v, *, off=1):
    t = 0
    for k in range(3):
        t += v + off
    f = sys._getframe()
    return f.f_code.co_name, f.f_locals["off"], f.f_back.f_code.co_name


def stack_names(v):
    t = 0
    for k in range(3):
        t += v
    return [s.name for s in traceback.extract_stack(limit=3)]


def back_locals(v):
    t = 0
    for k in range(3):
        t += v
    return sys._getframe(1).f_locals.get("marker"), t


def raising(v, *, div=0):
    t = 0
    for k in range(3):
        t += v
    return t // div


class FrameOrder(unittest.TestCase):
    def test_own_frame_from_map(self):
        def caller():
            return list(map(own_frame, [1, 2]))

        want = ("own_frame", ["f", "k", "off", "t", "v"], "caller")
        for _ in range(ROUNDS):
            self.assertEqual(caller(), [want, want])

    def test_own_frame_with_a_keyword_only_parameter(self):
        def caller():
            return list(map(own_frame_kwonly, [1, 2]))

        def caller_partial():
            return sorted([1, 2], key=functools.partial(own_frame_kwonly, off=5))

        for _ in range(ROUNDS):
            self.assertEqual(caller(), [("own_frame_kwonly", 1, "caller")] * 2)
            self.assertEqual(caller_partial(), [1, 2])

    def test_other_native_loops(self):
        def by_sorted():
            return sorted([2, 1], key=lambda v: own_frame(v)[2])

        def by_max():
            return max([1, 2], key=lambda v: len(own_frame(v)[1]))

        def by_filter():
            return list(filter(lambda v: own_frame(v)[0] == "own_frame", [1, 2]))

        def by_key():
            seen = []

            def key(v):
                t = 0
                for k in range(3):
                    t += v
                seen.append(sys._getframe().f_back.f_code.co_name)
                return t

            return sorted([3, 1, 2], key=key), seen

        for _ in range(ROUNDS):
            self.assertEqual(by_sorted(), [2, 1])
            self.assertEqual(by_max(), 1)
            self.assertEqual(by_filter(), [1, 2])
            self.assertEqual(by_key(), ([1, 2, 3], ["by_key"] * 3))

    def test_the_stack_walk_is_in_order(self):
        def caller():
            return list(map(stack_names, [1, 2]))

        want = ["test_the_stack_walk_is_in_order", "caller", "stack_names"]
        for _ in range(ROUNDS):
            self.assertEqual(caller(), [want, want])

    def test_the_callers_locals_are_the_callers(self):
        def caller():
            marker = "mine"
            out = list(map(back_locals, [1, 2]))
            return out, sys._getframe().f_code.co_name, marker

        for _ in range(ROUNDS):
            self.assertEqual(
                caller(), ([("mine", 3), ("mine", 6)], "caller", "mine")
            )

    def test_the_caller_is_itself_afterwards(self):
        def caller():
            before = sys._getframe().f_code.co_name
            list(map(own_frame, [1]))
            after = sys._getframe()
            return before, after.f_code.co_name, after.f_back.f_code.co_name

        for _ in range(ROUNDS):
            self.assertEqual(
                caller(), ("caller", "caller", "test_the_caller_is_itself_afterwards")
            )

    def test_tracebacks_name_every_frame(self):
        def caller():
            return list(map(raising, [1, 2]))

        for _ in range(ROUNDS):
            try:
                caller()
            except ZeroDivisionError as e:
                names = [s.name for s in traceback.extract_tb(e.__traceback__)]
            self.assertEqual(
                names, ["test_tracebacks_name_every_frame", "caller", "raising"]
            )

    def test_nested_native_loops(self):
        def inner(v):
            t = 0
            for k in range(3):
                t += v
            f = sys._getframe()
            return f.f_code.co_name, f.f_back.f_code.co_name, f.f_back.f_back.f_code.co_name

        def middle(v):
            t = 0
            for k in range(2):
                t += v
            return list(map(inner, [v]))[0]

        def outer():
            return list(map(middle, [1, 2]))

        for _ in range(ROUNDS):
            self.assertEqual(outer(), [("inner", "middle", "outer")] * 2)


if __name__ == "__main__":
    unittest.main()
