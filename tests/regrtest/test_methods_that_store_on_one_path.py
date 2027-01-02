"""Methods that return early or store, called from short functions.

A short function that only reads, computes, and stores is evaluated without a
frame of its own, and so are the short methods that it calls. A method that
stores on one path and not on the other must store under its own names, and
once.
"""

import unittest

ROUNDS = 3000


class Tree:
    parent = None
    was_changed = False

    def __init__(self, parent=None):
        self.value = 1
        if parent is not None:
            self.parent = parent
        self._prefix = ""

    def changed(self):
        if self.was_changed:
            return
        if self.parent:
            self.parent.changed()
        self.was_changed = True

    @property
    def prefix(self):
        return self._prefix

    @prefix.setter
    def prefix(self, prefix):
        self.changed()
        self._prefix = prefix


class Flag:
    on = False

    def turn(self):
        if self.on:
            return
        self.on = True

    def turn_to(self, value):
        if self.on == value:
            return self
        self.on = value
        return self


class Sized:
    def __init__(self, n):
        self.n = n

    def __len__(self):
        return self.n


class Tally:
    def __init__(self):
        self.off = False
        self.counts = {"n": 0}
        self.seen = None

    def count(self):
        if self.off:
            return
        self.counts["n"] = self.counts["n"] + 1


def turn_and_note(flag, note):
    flag.turn()
    flag.note = note


def turn_and_keep(flag):
    kept = flag.turn()
    flag.kept = kept


def turn_to_and_note(flag, value, note):
    flag.turn_to(value)
    flag.note = note


def turn_two(a, b):
    a.turn()
    b.other = a


def count_and_measure(tally, sized):
    tally.count()
    tally.seen = len(sized)


def count_and_measure_later(tally, sized):
    tally.count()
    return sized.n + len(sized)


class StoreTests(unittest.TestCase):
    def test_setter_that_calls_a_method(self):
        for i in range(ROUNDS):
            root = Tree()
            leaf = Tree(root)
            leaf.prefix = i
            self.assertEqual(
                leaf.__dict__,
                {"value": 1, "parent": root, "_prefix": i,
                 "was_changed": True})
            self.assertEqual(
                root.__dict__,
                {"value": 1, "_prefix": "", "was_changed": True})
            leaf.prefix = "again"
            self.assertEqual(leaf._prefix, "again")

    def test_attribute_named_as_the_method_declares(self):
        for i in range(ROUNDS):
            flag = Flag()
            turn_and_note(flag, i)
            self.assertEqual(flag.__dict__, {"on": True, "note": i})
            turn_and_note(flag, -i)
            self.assertEqual(flag.__dict__, {"on": True, "note": -i})

    def test_result_of_the_call_is_kept(self):
        for _ in range(ROUNDS):
            flag = Flag()
            turn_and_keep(flag)
            self.assertEqual(flag.__dict__, {"on": True, "kept": None})

    def test_argument_is_stored(self):
        for i in range(ROUNDS):
            flag = Flag()
            turn_to_and_note(flag, i % 3, i)
            expected = {"note": i}
            if i % 3:
                expected["on"] = i % 3
            self.assertEqual(flag.__dict__, expected)

    def test_two_objects(self):
        for _ in range(ROUNDS):
            a, b = Flag(), Flag()
            turn_two(a, b)
            self.assertEqual(a.__dict__, {"on": True})
            self.assertEqual(b.__dict__, {"other": a})

    def test_mostly_the_path_that_returns(self):
        on = Flag()
        on.turn()
        for i in range(ROUNDS):
            turn_and_note(on, i)
            if i % 50 == 0:
                flag = Flag()
                turn_and_note(flag, i)
                self.assertEqual(flag.__dict__, {"on": True, "note": i})
        self.assertEqual(on.__dict__, {"on": True, "note": ROUNDS - 1})

    def test_items_are_stored_once(self):
        for function in (count_and_measure, count_and_measure_later):
            with self.subTest(function=function.__name__):
                for mostly_off in (False, True):
                    tally, times = Tally(), 0
                    sized = Sized(4)
                    for i in range(ROUNDS):
                        tally.off = mostly_off and i % 50 != 0
                        times += not tally.off
                        function(tally, sized if i % 7 else [1, 2, 3, 4]
                                 if function is count_and_measure else sized)
                        self.assertEqual(tally.counts, {"n": times})


if __name__ == "__main__":
    unittest.main()
