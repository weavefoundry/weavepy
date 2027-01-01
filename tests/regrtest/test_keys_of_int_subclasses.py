"""Dictionaries subscripted by instances of int subclasses, which are keys
of their own, and iterators that hold what they walk."""

import collections
import gc
import types
import unittest

ROUNDS = 300


class Own(int):
    def __hash__(self):
        return 77

    def __eq__(self, other):
        return self is other


class Plain(int):
    pass


class NoHash(int):
    __hash__ = None


def read(d, k):
    return d[k]


def delete(d, k):
    del d[k]


class Keys(unittest.TestCase):
    def raises_for(self, f, make, key):
        for _ in range(ROUNDS):
            d = make()
            with self.assertRaises(KeyError) as cm:
                f(d, key)
            self.assertIs(cm.exception.args[0], key)
            self.assertEqual(len(d), 1)

    def test_own_hash(self):
        for make in (lambda: {1: "a"},
                     lambda: collections.OrderedDict({1: "a"}),
                     lambda: collections.defaultdict(None, {1: "a"})):
            with self.subTest(make=make):
                self.raises_for(read, make, Own(1))
                self.raises_for(delete, make, Own(1))
        self.raises_for(read, lambda: types.MappingProxyType({1: "a"}),
                        Own(1))
        key = Own(1)
        for _ in range(ROUNDS):
            d = {1: "a", key: "b"}
            self.assertEqual(read(d, key), "b")
            self.assertEqual(read(types.MappingProxyType(d), key), "b")
            delete(d, key)
            self.assertEqual(d, {1: "a"})

    def test_misses_name_the_key(self):
        for key in (Plain(9), False):
            self.raises_for(read, lambda: {1: "a"}, key)
            self.raises_for(delete, lambda: {1: "a"}, key)

    def test_inherited_hash(self):
        for _ in range(ROUNDS):
            d = {1: "a", 2: "b"}
            self.assertEqual(read(d, Plain(1)), "a")
            self.assertEqual(read(d, True), "a")
            delete(d, Plain(1))
            self.assertEqual(d, {2: "b"})

    def test_no_hash(self):
        for _ in range(ROUNDS):
            d = {3: "a"}
            with self.assertRaisesRegex(TypeError, "'NoHash'"):
                read(d, NoHash(3))
            with self.assertRaisesRegex(TypeError, "'NoHash'"):
                read({}, NoHash(3))
            with self.assertRaisesRegex(TypeError, "'NoHash'"):
                delete(d, NoHash(3))
            self.assertEqual(d, {3: "a"})

    def test_positions(self):
        for _ in range(ROUNDS):
            xs = ["a", "b", "c"]
            self.assertEqual(read(xs, Own(1)), "b")
            self.assertEqual(read((7, 8), NoHash(1)), 8)
            delete(xs, Own(1))
            delete(xs, False)
            self.assertEqual(xs, ["c"])

    def test_nothing_to_delete(self):
        for _ in range(ROUNDS):
            for x in ((1,), "a", {1}, range(3), 5, memoryview(b"abc")):
                with self.assertRaises(TypeError):
                    delete(x, 0)


class Lifetimes(unittest.TestCase):
    def test_loops(self):
        events = []

        def dying(base, value):
            class Dying(base):
                def __del__(self):
                    events.append("gone")
            return lambda: Dying(value)

        def loop(make):
            for _ in make():
                events.append("item")
            events.append("after")

        def unpack(make):
            a, b = make()
            events.append("after")

        def number(make):
            for i, _ in enumerate(make()):
                events.append("item")
            events.append("after")

        def keep(make):
            it = iter(make())
            events.append("made")
            next(it)
            events.append("item")
            del it
            gc.collect(0)
            events.append("after")

        for base, value in ((str, "ab"), (bytes, b"ab"), (tuple, (1, 2)),
                            (list, [1, 2]), (dict, {1: 1, 2: 2}),
                            (set, {1, 2}), (frozenset, {1, 2})):
            make = dying(base, value)
            with self.subTest(base=base):
                for _ in range(ROUNDS):
                    del events[:]
                    loop(make)
                    self.assertEqual(events,
                                     ["item", "item", "gone", "after"])
                    del events[:]
                    number(make)
                    self.assertEqual(events,
                                     ["item", "item", "gone", "after"])
                    del events[:]
                    unpack(make)
                    self.assertEqual(events, ["gone", "after"])
                    del events[:]
                    keep(make)
                    self.assertEqual(events,
                                     ["made", "item", "gone", "after"])


if __name__ == "__main__":
    unittest.main()
