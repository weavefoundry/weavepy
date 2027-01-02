"""`reversed()` of every sequence, and iterators over frozensets.

None of them copies what it goes over, so they answer for how many items
are left, pickle and copy by place, and see what a mutable sequence has
become since.
"""

import array
import collections
import copy
import operator
import pickle
import unittest


class Rows(list):
    pass


class Table(dict):
    pass


def sequences(n):
    text = "".join(chr(0x61 + i % 26) for i in range(n))
    return [
        list(range(n)),
        tuple(range(n)),
        Rows(range(n)),
        range(n),
        text,
        text.replace("c", "\u00e9"),
        text.replace("d", "\U0001f600"),
        text.replace("e", "\ud800"),
        text.encode(),
        bytearray(text.encode()),
        memoryview(text.encode()),
        array.array("i", range(n)),
        collections.deque(range(n)),
        dict.fromkeys(range(n)),
        dict.fromkeys(range(n)).keys(),
        dict.fromkeys(range(n)).values(),
        dict.fromkeys(range(n)).items(),
        Table.fromkeys(range(n)),
        collections.OrderedDict.fromkeys(range(n)),
    ]


SIZES = [0, 1, 2, 3, 100, 255, 256, 257, 700]


class Reversed(unittest.TestCase):
    def test_items_and_what_is_left(self):
        for n in SIZES:
            for seq in sequences(n):
                want = list(seq)[::-1]
                self.assertEqual(list(reversed(seq)), want)
                it = reversed(seq)
                hints = not isinstance(seq, collections.OrderedDict)
                for i, x in enumerate(want):
                    if hints and (i < 5 or i > n - 3):
                        self.assertEqual(operator.length_hint(it), n - i)
                    self.assertEqual(next(it), x)
                self.assertEqual(operator.length_hint(it), 0)
                for _ in range(3):
                    self.assertRaises(StopIteration, next, it)

    def test_copies_and_pickles(self):
        for n in SIZES:
            for seq in sequences(n):
                if isinstance(seq, (memoryview, collections.deque)) or (
                        isinstance(seq, str) and "\ud800" in seq):
                    continue
                want = list(seq)[::-1]
                for steps in (0, 1, 2, 3, n):
                    it = reversed(seq)
                    for _ in range(min(steps, n)):
                        next(it)
                    try:
                        again = pickle.loads(pickle.dumps(it))
                    except TypeError:
                        continue
                    twin = copy.copy(it)
                    self.assertEqual(list(again), want[steps:])
                    self.assertEqual(list(twin), want[steps:])
                    self.assertEqual(list(it), want[steps:])

    def test_setstate(self):
        for make in (tuple, bytes, "".join):
            for n in (5, 300):
                xs = [chr(97 + i % 26) for i in range(n)]
                if make is bytes:
                    xs = [ord(c) for c in xs]
                seq = make(xs)
                it = reversed(seq)
                it.__setstate__(2)
                self.assertEqual(list(it), [xs[2], xs[1], xs[0]])
                it = reversed(seq)
                it.__setstate__(10**6)
                self.assertEqual(len(list(it)), n)
                it = reversed(seq)
                it.__setstate__(-1)
                self.assertEqual(list(it), [])

    def test_mutable_sequences_are_live(self):
        for n in (4, 400):
            for seq in (list(range(100, 100 + n)), bytearray(b"abcd" * (n // 4)),
                        Rows(range(100, 100 + n))):
                it = reversed(seq)
                last = seq[-1]
                self.assertEqual(next(it), last)
                seq[0] = 1
                seq.append(5)
                self.assertEqual(list(it)[-1], 1)
                it = reversed(seq)
                next(it)
                del seq[2:]
                self.assertEqual(list(it), [])

    def test_dict_changed_meanwhile(self):
        for d in ({i: i for i in range(400)}, Table((i, i) for i in range(400))):
            for view in (d, d.keys(), d.items(), d.values()):
                it = reversed(view)
                next(it)
                d[object()] = 1
                with self.assertRaises(RuntimeError):
                    next(it)
                d.popitem()

    def test_in_loops(self):
        for seq in sequences(300):
            total = 0
            for _ in range(50):
                for x in reversed(seq):
                    total += 1
                    if total % 300 == 7:
                        break
            want = list(seq)[::-1]
            self.assertEqual([x for x in reversed(seq)], want)
            a, *rest = reversed(seq)
            self.assertEqual([a] + rest, want)


class FrozensetIterators(unittest.TestCase):
    def test_what_is_left(self):
        for n in SIZES:
            for kind in (set, frozenset):
                s = kind(range(n))
                it = iter(s)
                seen = []
                for i in range(n):
                    if i < 4:
                        self.assertEqual(operator.length_hint(it), n - i)
                    seen.append(next(it))
                self.assertRaises(StopIteration, next, it)
                self.assertRaises(StopIteration, next, it)
                self.assertEqual(sorted(seen), list(range(n)))
                self.assertEqual(seen, list(s))

    def test_copies(self):
        for n in (3, 300):
            s = frozenset(range(n))
            for steps in (0, 1, 3):
                it = iter(s)
                got = [next(it) for _ in range(steps)]
                rest = list(copy.copy(it))
                self.assertEqual(sorted(got + rest), list(range(n)))
                self.assertEqual(sorted(got + list(it)), list(range(n)))

    def test_first_of_a_temporary(self):
        for n in (1, 30, 3000):
            got = [next(iter(frozenset([i + j * 7 for j in range(n)]))) for i in range(50)]
            self.assertTrue(all((x - i) % 7 == 0 for i, x in enumerate(got)))


if __name__ == "__main__":
    unittest.main()
