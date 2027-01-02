"""When built-ins ask an iterable for its length, and what else hot code does
to lists and to modules' attributes.

`list`, `sorted`, and the like ask after they have made the iterator;
`tuple`, `set`, `dict.fromkeys`, and others never ask. A `__len__` that is
written in Python, and slow, tells which.
"""

import functools
import itertools
import math
import types
import unittest
import weakref


class Log:
    """An iterable that notes what is asked of it."""

    def __init__(self, items=(1, 2)):
        self.items = items
        self.seen = []

    def __iter__(self):
        self.seen.append("iter")
        return iter(self.items)

    def __len__(self):
        self.seen.append("len")
        return len(self.items)


class LengthTests(unittest.TestCase):
    def asked(self, func, items=(1, 2)):
        for _ in range(120):
            log = Log(items)
            func(log)
        return log.seen

    def test_never(self):
        def star(*args):
            return args

        def unpack(x):
            a, b = x

        pairs = (("a", 1), ("b", 2))
        for name, func, items in [
            ("tuple", tuple, (1, 2)),
            ("set", set, (1, 2)),
            ("frozenset", frozenset, (1, 2)),
            ("dict", dict, pairs),
            ("fromkeys", dict.fromkeys, (1, 2)),
            ("set.union", {5}.union, (1, 2)),
            ("set.update", {5}.update, (1, 2)),
            ("set.intersection", {5}.intersection, (1, 2)),
            ("min", min, (1, 2)),
            ("max", max, (1, 2)),
            ("sum", sum, (1, 2)),
            ("any", any, (0, 0)),
            ("prod", math.prod, (1, 2)),
            ("product", itertools.product, (1, 2)),
            ("permutations", itertools.permutations, (1, 2)),
            ("reduce", lambda x: functools.reduce(max, x), (1, 2)),
            ("unpack", unpack, (1, 2)),
            ("star", lambda x: star(*x), (1, 2)),
            ("set display", lambda x: {*x}, (1, 2)),
            ("for", lambda x: [y for y in x], (1, 2)),
        ]:
            with self.subTest(name):
                self.assertEqual(self.asked(func, items), ["iter"])

    def test_after_the_iterator(self):
        def rest(x):
            a, *b = x

        def grown(x):
            xs = [0]
            xs += x
            return xs

        for name, func in [
            ("list", list),
            ("list.__init__", [].__init__),
            ("sorted", sorted),
            ("extend", lambda x: [].extend(x)),
            ("+=", grown),
            ("list display", lambda x: [0, *x]),
            ("bytes", bytes),
        ]:
            with self.subTest(name):
                self.assertEqual(self.asked(func), ["iter", "len"])

    def test_a_length_that_raises(self):
        class Bad(Log):
            def __len__(self):
                raise ValueError("no length")

        def hot(func):
            for _ in range(200):
                try:
                    out = func(Bad())
                except ValueError as e:
                    out = str(e)
            return out

        self.assertEqual(hot(list), "no length")
        self.assertEqual(hot(sorted), "no length")
        self.assertEqual(hot(tuple), (1, 2))
        self.assertEqual(hot(set), {1, 2})
        self.assertEqual(hot(dict.fromkeys), {1: None, 2: None})


class RemoveTests(unittest.TestCase):
    def test_items_by_value(self):
        class One(int):
            pass

        def hot(items, x):
            for _ in range(400):
                xs = list(items)
                try:
                    xs.remove(x)
                except ValueError as e:
                    out = str(e)
                else:
                    out = xs[:]
                xs.insert(0, x)
            return out

        missing = "list.remove(x): x not in list"
        nan = float("nan")
        for items, x, expected in [
            ([(1, 2), (1, 3)], (1, 3), [(1, 2)]),
            ([(1, 2), (1, 2, 3)], (1, 2, 3), [(1, 2)]),
            ([(1, 2, 3)], (1, 2), missing),
            ([("a", None, int, 0)], ("a", None, int, 0.0), []),
            ([("a", None, int, 0)], ("a", None, str, 0), missing),
            ([(1, (2, 3))], (1, (2, 3)), []),
            ([(1, (2, 3))], (1, (2, 4)), missing),
            ([(One(1), 2)], (1, 2), []),
            ([()], (), []),
            ([(nan,)], (nan,), []),
            ([1, 2], (1,), missing),
            ([[1], [2]], [2], [[1]]),
        ]:
            with self.subTest(items=items, x=x):
                self.assertEqual(hot(items, x), expected)
                self.assertEqual(items.count(x), len([y for y in items if y == x]))

    def test_items_with_code(self):
        class Same:
            asked = 0

            def __eq__(self, other):
                Same.asked += 1
                return True

        def hot():
            for i in range(400):
                xs = [(1, i), (2, Same())]
                xs.remove((2, i))
            return xs

        self.assertEqual(hot(), [(1, 399)])
        self.assertEqual(Same.asked, 400)


class ModuleStoreTests(unittest.TestCase):
    def test_what_leaves(self):
        class Held:
            def __init__(self):
                self.module = math

        class Loud:
            def __del__(self):
                log.append(len(log))

        log = []
        held = Held()
        math.extra = None

        def hot():
            for i in range(600):
                held.module.extra = [Loud()]
                log.append("stored")
                held.module.extra = i
                log.append("replaced")

        try:
            hot()
            self.assertEqual(math.extra, 599)
        finally:
            del math.extra
        self.assertEqual(log[:6], ["stored", 1, "replaced", "stored", 4, "replaced"])
        self.assertEqual(len(log), 1800)

    def test_reads_see_the_store(self):
        module = types.ModuleType("made")
        module.value = []

        def hot():
            total = 0
            for i in range(1000):
                module.value = [i]
                total += module.value[0]
            return total

        self.assertEqual(hot(), sum(range(1000)))

        class Thing:
            pass

        def reaped():
            module.value = Thing()
            ref = weakref.ref(module.value)
            module.value = None
            return ref()

        for _ in range(300):
            self.assertIsNone(reaped())


if __name__ == "__main__":
    unittest.main()
