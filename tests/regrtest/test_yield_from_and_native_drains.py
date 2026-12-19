"""Generators that delegate to a list, tuple, range or iterator with
yield from (heapq.merge's tail, flatteners), drained by list(), sum(),
for loops and next(), with send(), throw(), close() and gi_yieldfrom
along the way; list() and tuple() of itertools objects; and
deque.extend of lists and tuples, in warm loops."""

import collections
import heapq
import itertools
import unittest


def tail(xs):
    if xs:
        yield from xs
        return
    yield 0


def flatten(rows):
    for r in rows:
        yield from r


def mixed(xs):
    yield "start"
    got = yield from xs
    yield got


def inner():
    x = yield 1
    yield x
    return "done"


def outer():
    r = yield from inner()
    yield r


class Fin:
    deleted = 0

    def __del__(self):
        Fin.deleted += 1


class YieldFromSequencesTest(unittest.TestCase):
    def test_drains(self):
        for i in range(400):
            self.assertEqual(list(tail([1, 2, i])), [1, 2, i])
            self.assertEqual(list(tail(())), [0])
            self.assertEqual(list(tail((4, 5))), [4, 5])
            self.assertEqual(sum(tail(range(5))), 10)
            self.assertEqual(list(flatten([[1], (2, 3), range(4, 6), []])), [1, 2, 3, 4, 5])
            self.assertEqual(list(mixed([7, 8])), ["start", 7, 8, None])
            self.assertEqual(list(mixed(iter([9]))), ["start", 9, None])
            self.assertEqual(list(heapq.merge([1, 4], [2, 3])), [1, 2, 3, 4])
            self.assertEqual(list(heapq.merge([1, 5], [2])), [1, 2, 5])
            total = 0
            for v in tail([i, i]):
                total += v
            self.assertEqual(total, 2 * i)

    def test_list_mutation_during(self):
        for _ in range(200):
            xs = [1, 2]
            g = tail(xs)
            self.assertEqual(next(g), 1)
            xs.append(3)
            self.assertEqual(list(g), [2, 3])
            g = tail(xs)
            self.assertEqual(list(g), [1, 2, 3])
            xs.append(4)
            self.assertEqual(list(g), [])

    def test_protocol(self):
        for _ in range(200):
            g = tail([1, 2, 3])
            self.assertEqual(next(g), 1)
            self.assertIsNotNone(g.gi_yieldfrom)
            self.assertEqual(g.send(None), 2)
            with self.assertRaises(AttributeError):
                g.send(5)
            g = tail([1, 2])
            next(g)
            with self.assertRaises(KeyError):
                g.throw(KeyError("k"))
            self.assertEqual(list(g), [])
            g = tail([1, 2])
            next(g)
            g.close()
            self.assertEqual(list(g), [])
            g = outer()
            self.assertEqual(next(g), 1)
            self.assertEqual(g.send("x"), "x")
            self.assertEqual(next(g), "done")
            g = tail([1, 2])
            self.assertEqual(list(g), [1, 2])
            self.assertIsNone(g.gi_yieldfrom)

    def test_items_released(self):
        Fin.deleted = 0
        for _ in range(100):
            for f in tail([Fin(), Fin()]):
                self.assertIsInstance(f, Fin)
            del f
        self.assertEqual(Fin.deleted, 200)


class ItertoolsDrainsTest(unittest.TestCase):
    def test_drains(self):
        xs = [5, 3, 8, 1, 9, 2]
        for _ in range(300):
            self.assertEqual(list(itertools.compress(xs, [1, 0, 1, 0, 1, 0])), [5, 8, 9])
            self.assertEqual(tuple(itertools.compress(xs, [True, None, 0, 2])), (5, 1))
            self.assertEqual(list(itertools.compress(xs, ["", "a"])), [3])
            self.assertEqual(list(itertools.islice(xs, 1, None, 2)), [3, 1, 2])
            self.assertEqual(list(itertools.accumulate(xs)), [5, 8, 16, 17, 26, 28])
            self.assertEqual(list(itertools.accumulate([1.5, 2], initial=1)), [1, 2.5, 4.5])
            self.assertEqual(list(itertools.pairwise(xs[:3])), [(5, 3), (3, 8)])
            self.assertEqual(list(itertools.chain.from_iterable([[1, 2], [3]])), [1, 2, 3])
            self.assertEqual(list(itertools.batched(xs, 4)), [(5, 3, 8, 1), (9, 2)])
            c = itertools.compress(iter(xs), itertools.repeat(1))
            self.assertEqual(next(c), 5)
            self.assertEqual(list(c), xs[1:])
            self.assertEqual(list(c), [])

    def test_partial_then_general(self):
        class Truthy:
            def __bool__(self):
                return True
        for _ in range(200):
            sel = [1, 0, Truthy(), 1]
            self.assertEqual(list(itertools.compress("abcd", sel)), ["a", "c", "d"])


class DequeExtendTest(unittest.TestCase):
    def test_extend(self):
        for i in range(300):
            d = collections.deque(maxlen=4)
            d.extend([1, 2, 3, 4, 5, i])
            self.assertEqual(list(d), [3, 4, 5, i])
            d.extendleft((7, 8))
            self.assertEqual(list(d), [8, 7, 3, 4])
            e = collections.deque([0])
            e.extend(())
            e.extend([1])
            e.extendleft([])
            self.assertEqual(list(e), [0, 1])
            e.extend(e)
            self.assertEqual(list(e), [0, 1, 0, 1])
            e.extend(range(2))
            self.assertEqual(len(e), 6)
        with self.assertRaises(TypeError):
            collections.deque().extend(5)


if __name__ == "__main__":
    unittest.main()
