"""Array iterators stepped in place: `for x in a`, `iter(a)` and `next()`,
`enumerate(a)`, `zip(a, b)`, `list(zip(...))`, and stepped slices
`a[::k]`, in warm code. Each must see the array as it is at each step
(items appended or removed during the loop), end the way the iterator's
`__next__` ends (an exhausted iterator stays exhausted), and leave every
other iterator alone."""
import array
import pickle
import sys
import unittest

ROUNDS = 2000


def warm(check, *args):
    """`check`'s answers over a warm loop, which must all agree."""
    seen = None
    for _ in range(ROUNDS):
        got = check(*args)
        if seen is None:
            seen = got
        else:
            assert got == seen, (got, seen)
    return seen


class Loops(unittest.TestCase):
    def test_for_each_typecode(self):
        def total(a):
            s = 0
            for x in a:
                s += x
            return s
        for code in "bBhHiIlLqQ":
            a = array.array(code, [1, 2, 3, 100])
            self.assertEqual(warm(total, a), 106, code)
        for code in "fd":
            self.assertEqual(warm(total, array.array(code, [0.5, 1.5])), 2.0)

    def test_items_appended_in_the_loop_are_reached(self):
        def grow():
            a = array.array("i", [1, 2, 3])
            out = []
            for x in a:
                out.append(x)
                if x < 3 and len(a) < 6:
                    a.append(x + 10)
            return out, a.tolist()
        self.assertEqual(warm(grow), ([1, 2, 3, 11, 12], [1, 2, 3, 11, 12]))

    def test_items_removed_in_the_loop_end_it_early(self):
        def shrink():
            a = array.array("i", range(6))
            out = []
            for x in a:
                out.append(x)
                a.pop()
            return out
        self.assertEqual(warm(shrink), [0, 1, 2])

    def test_unicode_arrays_give_characters(self):
        def chars(a):
            return [c for c in a]
        self.assertEqual(warm(chars, array.array("u", "hey")), ["h", "e", "y"])
        self.assertEqual(warm(chars, array.array("w", "ok")), ["o", "k"])

    def test_big_unsigned_items(self):
        def items(a):
            return [x for x in a]
        top = 2 ** 64 - 1
        self.assertEqual(warm(items, array.array("Q", [top, 1])), [top, 1])

    def test_a_subclass_with_its_own_iter(self):
        class Rev(array.array):
            def __iter__(self):
                return iter(self.tolist()[::-1])

        def items(a):
            return [x for x in a]
        self.assertEqual(warm(items, Rev("i", [1, 2, 3])), [3, 2, 1])

        def pairs(a):
            return list(enumerate(a))
        self.assertEqual(warm(pairs, Rev("i", [1, 2])), [(0, 2), (1, 1)])


class IterAndNext(unittest.TestCase):
    def test_iter_gives_the_array_iterator(self):
        a = array.array("d", [1.0, 2.0])

        def make(a):
            it = iter(a)
            return type(it).__name__, next(it), next(it), next(it, "end")
        self.assertEqual(warm(make, a), ("arrayiterator", 1.0, 2.0, "end"))

    def test_an_exhausted_iterator_stays_exhausted(self):
        def run():
            a = array.array("i", [1])
            it = iter(a)
            first = next(it)
            with self.assertRaises(StopIteration):
                next(it)
            a.append(2)
            # (CPython drops the array at the end: gh-128961.)
            return first, next(it, "still done")
        self.assertEqual(warm(run), (1, "still done"))

    def test_an_iterator_before_its_end_sees_appends(self):
        def run():
            a = array.array("i", [1])
            it = iter(a)
            next(it)
            a.append(5)
            return next(it)
        self.assertEqual(warm(run), 5)

    def test_pickling_a_partly_used_iterator(self):
        a = array.array("i", [4, 5, 6])
        it = iter(a)
        next(it)
        copy = pickle.loads(pickle.dumps(it))
        self.assertEqual(list(copy), [5, 6])
        self.assertEqual(list(it), [5, 6])

    def test_under_a_tracer(self):
        events = []

        def tracer(frame, event, arg):
            events.append(event)
            return None
        a = array.array("i", [1, 2])
        sys.settrace(tracer)
        try:
            it = iter(a)
            got = (next(it), list(enumerate(a)), list(zip(a, a)))
        finally:
            sys.settrace(None)
        self.assertEqual(got, (1, [(0, 1), (1, 2)], [(1, 1), (2, 2)]))
        self.assertEqual(next(it), 2)


class Adapters(unittest.TestCase):
    def test_enumerate(self):
        def pairs(a):
            return [(i, x) for i, x in enumerate(a)]
        self.assertEqual(warm(pairs, array.array("i", [7, 8, 9])),
                         [(0, 7), (1, 8), (2, 9)])
        self.assertEqual(warm(pairs, array.array("d")), [])

        def started(a):
            return list(enumerate(a, 10))
        self.assertEqual(warm(started, array.array("B", [1, 2])),
                         [(10, 1), (11, 2)])

    def test_enumerate_sees_appends(self):
        def run():
            a = array.array("i", [1, 2])
            out = []
            for i, x in enumerate(a):
                out.append((i, x))
                if i == 0:
                    a.append(3)
            return out
        self.assertEqual(warm(run), [(0, 1), (1, 2), (2, 3)])

    def test_zip_of_two_arrays(self):
        def pairs(a, b):
            return [(x, y) for x, y in zip(a, b)]
        a = array.array("i", [1, 2, 3])
        b = array.array("d", [0.5, 1.5])
        self.assertEqual(warm(pairs, a, b), [(1, 0.5), (2, 1.5)])
        self.assertEqual(warm(pairs, b, a), [(0.5, 1), (1.5, 2)])

        def listed(a, b):
            return list(zip(a, b))
        self.assertEqual(warm(listed, a, a), [(1, 1), (2, 2), (3, 3)])

    def test_zip_of_one_iterator_twice(self):
        def pairs(a):
            it = iter(a)
            return list(zip(it, it))
        self.assertEqual(warm(pairs, array.array("i", range(5))),
                         [(0, 1), (2, 3)])

    def test_zip_drops_the_first_item_when_the_second_ends(self):
        def run():
            a = iter(array.array("i", [1, 2, 3]))
            b = iter(array.array("i", [9]))
            out = list(zip(a, b))
            return out, list(a)
        # (The first source's item taken before the second ends is lost,
        # as CPython's zip loses it.)
        self.assertEqual(warm(run), ([(1, 9)], [3]))

    def test_zip_with_a_list_and_strict(self):
        def pairs(a, xs):
            return list(zip(a, xs))
        a = array.array("h", [1, 2])
        self.assertEqual(warm(pairs, a, ["x", "y", "z"]), [(1, "x"), (2, "y")])

        def strict(a, xs):
            try:
                return list(zip(a, xs, strict=True))
            except ValueError as e:
                return str(e)
        self.assertIn("longer", warm(strict, a, ["x", "y", "z"]))
        self.assertEqual(warm(strict, a, "pq"), [(1, "p"), (2, "q")])

    def test_map_sum_sorted_and_islice(self):
        import itertools
        a = array.array("i", [3, 1, 2])

        def run(a):
            return (list(map(abs, a)), sum(a), sorted(a),
                    list(itertools.islice(a, 1, None)), tuple(a), max(a))
        self.assertEqual(warm(run, a), ([3, 1, 2], 6, [1, 2, 3], [1, 2],
                                        (3, 1, 2), 3))


class Indexing(unittest.TestCase):
    def test_each_typecode_and_negative_indexes(self):
        def read(a):
            return a[0], a[-1], a[1], a[-2]
        for code in "bBhHiIlLqQ":
            a = array.array(code, [1, 2, 3])
            self.assertEqual(warm(read, a), (1, 3, 2, 2), code)
        self.assertEqual(warm(read, array.array("d", [0.5, 1.5, 2.5])),
                         (0.5, 2.5, 1.5, 1.5))
        self.assertEqual(warm(read, array.array("f", [0.5, 1.5])),
                         (0.5, 1.5, 1.5, 0.5))
        self.assertEqual(warm(read, array.array("u", "abc")),
                         ("a", "c", "b", "b"))
        top = 2 ** 64 - 1
        self.assertEqual(warm(read, array.array("Q", [top, 5])),
                         (top, 5, 5, top))

    def test_out_of_range(self):
        def read(a, i):
            try:
                return a[i]
            except IndexError as e:
                return str(e)
        a = array.array("i", [1, 2])
        for i in (2, -3, 10 ** 6, -(10 ** 6)):
            self.assertEqual(warm(read, a, i), "array index out of range")
        self.assertEqual(warm(read, a, 10 ** 30), "cannot fit 'int' into an index-sized integer")

    def test_index_objects_and_bools(self):
        class Index:
            def __index__(self):
                return -1
        a = array.array("i", [4, 5])

        def read(a, i):
            return a[i]
        self.assertEqual(warm(read, a, Index()), 5)
        self.assertEqual(warm(read, a, True), 5)

    def test_reads_follow_changes(self):
        def run():
            a = array.array("i", [1, 2])
            first = a[1]
            a[1] = 9
            a.append(7)
            return first, a[1], a[2], a[-1]
        self.assertEqual(warm(run), (2, 9, 7, 7))

    def test_a_subclass_getitem(self):
        class Doubled(array.array):
            def __getitem__(self, i):
                return 2 * super().__getitem__(i)

        def read(a):
            return a[1]
        self.assertEqual(warm(read, Doubled("i", [1, 2])), 4)

        class Sub(array.array):
            pass
        self.assertEqual(warm(read, Sub("i", [1, 3])), 3)

    def test_len(self):
        def size(a):
            return len(a)
        a = array.array("d", [1.0, 2.0, 3.0])
        self.assertEqual(warm(size, a), 3)
        self.assertEqual(warm(size, array.array("u", "ab")), 2)
        self.assertEqual(warm(size, array.array("q")), 0)

        class Fixed(array.array):
            def __len__(self):
                return 42
        self.assertEqual(warm(size, Fixed("i", [1])), 42)

        def grown():
            b = array.array("h")
            out = []
            for i in range(3):
                b.append(i)
                out.append(len(b))
            return out
        self.assertEqual(warm(grown), [1, 2, 3])

    def test_an_owned_temporary(self):
        def read(xs):
            return array.array("i", xs)[1]
        self.assertEqual(warm(read, [5, 6]), 6)


class SteppedSlices(unittest.TestCase):
    def test_steps_and_bounds(self):
        a = array.array("i", range(10))
        want = list(range(10))
        cases = [(None, None, 2), (1, None, 3), (None, None, -1), (8, 1, -2),
                 (-3, None, 1), (5, 2, 1), (None, None, 20), (0, 0, 2),
                 (-100, 100, 4), (9, None, -3)]
        for start, stop, step in cases:
            sl = slice(start, stop, step)

            def cut(a):
                return a[sl]
            got = warm(cut, a)
            self.assertIsInstance(got, array.array)
            self.assertEqual(got.typecode, "i")
            self.assertEqual(got.tolist(), want[sl], sl)

    def test_float_and_char_arrays(self):
        d = array.array("d", [0.5, 1.5, 2.5, 3.5])

        def cut(a):
            return a[::2]
        self.assertEqual(warm(cut, d).tolist(), [0.5, 2.5])
        self.assertEqual(warm(cut, array.array("u", "abcd")).tounicode(), "ac")

    def test_a_copy_not_a_view(self):
        a = array.array("i", [1, 2, 3, 4])
        b = a[::2]
        b[0] = 99
        self.assertEqual(a[0], 1)

    def test_a_zero_step_and_a_bad_bound(self):
        a = array.array("i", [1, 2])
        with self.assertRaises(ValueError):
            a[::0]
        with self.assertRaises(TypeError):
            a["x"::2]

        class Index:
            def __index__(self):
                return 1
        self.assertEqual(a[Index()::2].tolist(), [2])

    def test_a_subclass_slice(self):
        class Sub(array.array):
            pass
        s = Sub("i", range(6))
        got = s[::2]
        self.assertEqual(got.tolist(), [0, 2, 4])


if __name__ == "__main__":
    unittest.main()
