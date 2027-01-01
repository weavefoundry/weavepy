"""Loops over itertools.chain.from_iterable(gen), whose iterables a
generator gives one at a time."""

import gc
import sys
import unittest
from itertools import chain, islice

ROUNDS = 300
flat = chain.from_iterable


def checked(x):
    try:
        return x + 1
    except TypeError:
        return x


class Own:
    def __init__(self, *items):
        self.items = items

    def __iter__(self):
        return iter(self.items)


class ByIndex:
    def __getitem__(self, i):
        if i > 2:
            raise IndexError(i)
        return i * 10


def kinds():
    yield [1, 2]
    yield []
    yield (3,)
    yield "ab"
    yield range(4, 6)
    yield {6: 0, 7: 0}
    yield {8}
    yield Own(9, 10)
    yield ByIndex()
    yield (x for x in (11, 12))
    yield iter([13, 14])
    yield map(checked, [14])
    yield b"\x10"
    yield [[17]]


KINDS = [1, 2, 3, "a", "b", 4, 5, 6, 7, 8, 9, 10, 0, 10, 20, 11, 12, 13, 14,
         15, 16, [17]]


class ChainsOfGeneratedIterables(unittest.TestCase):
    def test_every_kind(self):
        for _ in range(ROUNDS):
            out = []
            for x in flat(kinds()):
                out.append(x)
            self.assertEqual(out, KINDS)
            self.assertEqual([x for x in flat(kinds())], KINDS)
            self.assertEqual(list(x for x in flat(kinds())), KINDS)
            self.assertEqual(list(flat(kinds())), KINDS)

    def test_short_lists(self):
        for n in range(ROUNDS):
            total = 0
            for x in flat([i] for i in range(n % 7)):
                total += checked(x)
            self.assertEqual(total, sum(range(1, n % 7 + 1)))
            self.assertEqual(any(x == 3 for x in flat([i] for i in range(5))),
                             True)
            self.assertEqual(all(checked(x) for x in flat(
                [i, i] for i in range(5))), True)

    def test_pairs(self):
        for _ in range(ROUNDS):
            out = []
            for a, b in flat([(i, -i)] for i in range(4)):
                out.append(a * b)
            self.assertEqual(out, [0, -1, -4, -9])

    def test_order_of_work(self):
        def one(log):
            def source():
                for i in range(3):
                    log.append(("give", i))
                    yield [i, i + 10]
                log.append("end")

            for x in flat(source()):
                log.append(x)
            return log

        for _ in range(ROUNDS):
            self.assertEqual(one([]), [
                ("give", 0), 0, 10, ("give", 1), 1, 11, ("give", 2), 2, 12,
                "end"])

    def test_raises(self):
        def bad(n):
            for i in range(n):
                yield [i]
            raise ValueError(n)

        for n in range(ROUNDS):
            n %= 4
            out = []
            c = flat(bad(n))
            with self.assertRaises(ValueError) as cm:
                for x in c:
                    out.append(x)
            self.assertEqual(cm.exception.args, (n,))
            self.assertEqual(out, list(range(n)))
            self.assertEqual(list(c), [])

    def test_not_iterable(self):
        for _ in range(ROUNDS):
            out = []
            with self.assertRaisesRegex(TypeError, "not iterable"):
                for x in flat(y for y in ([1], 5, [2])):
                    out.append(x)
            self.assertEqual(out, [1])

    def test_kept_chain(self):
        for _ in range(ROUNDS):
            c = flat([i, i] for i in range(3))
            out = []
            for x in c:
                out.append(x)
                if x == 1:
                    break
            out.append("-")
            for x in c:
                out.append(x)
            self.assertEqual(out, [0, 0, 1, "-", 1, 2, 2])
            self.assertEqual(next(c, None), None)

    def test_shared_iterators(self):
        for _ in range(ROUNDS):
            it = iter([1, 2, 3])
            out = []
            for x in flat(y for y in (islice(it, 1), it, it)):
                out.append(x)
            self.assertEqual(out, [1, 2, 3])
            items = [1]
            it = iter(items)
            for x in flat(y for y in (it,)):
                pass
            items.append(2)
            self.assertEqual(list(it), [])

    def test_nested(self):
        def inner(i):
            for j in range(i):
                yield [(i, j)]

        for _ in range(ROUNDS):
            out = []
            for x in flat(flat(inner(i)) for i in range(4)):
                out.append(x)
            self.assertEqual(out, [(i, j) for i in range(4)
                                   for j in range(i)])

    def test_items_die_in_order(self):
        log = []

        class Loud:
            def __init__(self, n):
                self.n = n

            def __del__(self):
                log.append(self.n)

        def source():
            for i in range(3):
                log.append(("give", i))
                yield [Loud(i)]

        for _ in range(ROUNDS // 10):
            log.clear()
            for x in flat(source()):
                log.append(("have", x.n))
            del x
            gc.collect()
            self.assertEqual([e for e in log if isinstance(e, int)],
                             [0, 1, 2])
            self.assertEqual([e for e in log if not isinstance(e, int)],
                             [(w, i) for i in range(3)
                              for w in ("give", "have")])

    def test_deep_bodies(self):
        def down(n):
            return n if n == 0 else down(n - 1)

        def source():
            for i in range(3):
                yield [down(i * 10), i]

        for _ in range(ROUNDS):
            out = []
            for x in flat(source()):
                out.append(x)
            self.assertEqual(out, [0, 0, 0, 1, 0, 2])

    def test_frames(self):
        def source():
            yield [sys._getframe().f_back.f_code.co_name]

        for _ in range(ROUNDS):
            for name in flat(source()):
                self.assertEqual(name, "test_frames")


if __name__ == "__main__":
    unittest.main()
