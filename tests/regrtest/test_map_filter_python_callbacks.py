"""`for` loops over `map` and `filter` whose callback is a Python function
that calls or stores (no pure leaf), stepped from compiled code over a
list, a tuple and a range: results, a `StopIteration` from the callback
ending the loop, other errors, a list growing under the loop, re-entry,
and a truth test that runs code."""

import unittest

N = 300


class Box:
    def __init__(self):
        self.n = 0


box = Box()


def note(x):
    box.n = x
    return x


def twice(x):
    box.n += 1
    return [x, x]


def stop_at(limit):
    def f(x):
        box.n = x
        if x >= limit:
            raise StopIteration
        return x

    return f


def map_sum(f, src):
    total = 0
    for v in map(f, src):
        total += v
    return total


def filter_list(f, src):
    out = []
    for v in filter(f, src):
        out.append(v)
    return out


class Truth:
    def __init__(self, v):
        self.v = v

    def __bool__(self):
        box.n += 1
        return self.v % 2 == 0


def wrap(x):
    box.n = x
    return Truth(x)


class Bad:
    def __bool__(self):
        raise ValueError("no truth")


def bad(x):
    box.n = x
    return Bad()


class MapFilterCallbacks(unittest.TestCase):
    def test_map_sources(self):
        for i in range(N):
            self.assertEqual(map_sum(note, [1, 2, 3, 4]), 10)
            self.assertEqual(map_sum(note, (5, 6)), 11)
            self.assertEqual(map_sum(note, range(5)), 10)
            self.assertEqual(map_sum(note, []), 0)
        out = []
        for v in map(twice, ["a", "b"]):
            out.append(v)
        self.assertEqual(out, [["a", "a"], ["b", "b"]])

    def test_filter_sources(self):
        for i in range(N):
            self.assertEqual(filter_list(note, [0, 1, 0, 2, 3, 0]), [1, 2, 3])
            self.assertEqual(filter_list(note, (0, 0)), [])
            self.assertEqual(filter_list(note, range(4)), [1, 2, 3])
            self.assertEqual(filter_list(wrap, [1, 2, 3, 4]), [2, 4])

    def test_stop_iteration_ends(self):
        for i in range(N):
            self.assertEqual(map_sum(stop_at(3), [1, 2, 3, 4, 5]), 3)
            self.assertEqual(filter_list(stop_at(2), [1, 2, 3]), [1])

    def test_errors(self):
        def boom(x):
            box.n = x
            if x == 2:
                raise KeyError(x)
            return x

        for i in range(N):
            m = map(boom, [1, 2, 3])
            got = []
            with self.assertRaises(KeyError):
                for v in m:
                    got.append(v)
            self.assertEqual(got, [1])
            # (The map goes on past the item that raised.)
            self.assertEqual(list(m), [3])
            with self.assertRaisesRegex(ValueError, "no truth"):
                filter_list(bad, [1])
            f = filter(boom, [1, 2, 3])
            with self.assertRaises(KeyError):
                filter_list(lambda v: v, f)
            self.assertEqual(list(f), [3])

    def test_growing_list(self):
        for i in range(N):
            src = [1, 2]

            def grow(x):
                box.n = x
                if len(src) < 5:
                    src.append(x + 10)
                return x

            self.assertEqual(map_sum(grow, src), 1 + 2 + 11 + 12 + 21)
            src = [1, 2]
            self.assertEqual(filter_list(grow, src), [1, 2, 11, 12, 21])

    def test_reentry(self):
        for i in range(N):
            holder = []

            def skip(x):
                box.n = x
                # (The callback steps its own map: the next item is taken.)
                if x == 1:
                    holder.append(next(holder[0]))
                return x

            m = map(skip, [1, 2, 3, 4])
            holder.append(m)
            got = []
            for v in m:
                got.append(v)
            self.assertEqual(got, [1, 3, 4])
            self.assertEqual(holder[1:], [2])


if __name__ == "__main__":
    unittest.main()
