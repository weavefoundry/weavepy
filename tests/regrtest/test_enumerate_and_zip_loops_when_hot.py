"""Loops that unpack `enumerate(xs)` and `zip(xs, ys)` of lists and
tuples, once the code is hot: the same pairs, the same ends (sources of
unequal lengths, sequences that change under the loop, a strict zip's
error), and iterators someone else holds left where the loop's end
leaves them."""
import sys
import unittest

SIZES = (2, 300, 20000)


def enum_pairs(n, xs):
    out = None
    for _ in range(n):
        out = []
        for i, x in enumerate(xs):
            out.append((i, x))
    return out


def enum_sum(n, xs):
    t = 0
    for _ in range(n):
        for i, x in enumerate(xs):
            t += i + x
    return t


def enum_from(n, xs, start):
    out = None
    for _ in range(n):
        out = []
        for i, x in enumerate(xs, start):
            out.append((i, x))
    return out


def enum_whole(n, xs):
    out = None
    for _ in range(n):
        out = []
        for t in enumerate(xs):
            out.append(t)
    return out


def enum_nested(n, pairs):
    out = None
    for _ in range(n):
        out = []
        for i, (a, b) in enumerate(pairs):
            out.append((i, a, b))
    return out


def enum_of(n, make):
    out = None
    for _ in range(n):
        out = []
        for i, x in enumerate(make()):
            out.append((i, x))
    return out


def zip_pairs(n, xs, ys):
    out = None
    for _ in range(n):
        out = []
        for a, b in zip(xs, ys):
            out.append((a, b))
    return out


def zip_sum(n, xs, ys):
    t = 0
    for _ in range(n):
        for a, b in zip(xs, ys):
            t += a * b
    return t


def zip_strict(n, xs, ys):
    seen = 0
    for _ in range(n):
        try:
            for a, b in zip(xs, ys, strict=True):
                seen += 1
        except ValueError as e:
            seen += 1000 if "shorter" in str(e) or "longer" in str(e) else 0
    return seen


def zip_of(n, make_a, make_b):
    out = None
    for _ in range(n):
        out = []
        for a, b in zip(make_a(), make_b()):
            out.append((a, b))
    return out


def enum_held(n, xs):
    """The loop's `enumerate` kept: what it gives after its end."""
    out = None
    for _ in range(n):
        e = enumerate(xs)
        for i, x in e:
            pass
        out = next(e, "end")
    return out


def enum_over_held(n, xs):
    """The cursor under the loop's `enumerate` kept."""
    out = None
    for _ in range(n):
        it = iter(xs)
        for i, x in enumerate(it):
            pass
        out = next(it, "end")
    return out


def zip_first_held(n, xs, ys):
    """What a zip's first source holds after the second ends."""
    out = None
    for _ in range(n):
        it = iter(xs)
        for a, b in zip(it, ys):
            pass
        out = list(it)
    return out


def zip_held(n, xs, ys):
    out = None
    for _ in range(n):
        z = zip(xs, ys)
        for a, b in z:
            pass
        out = next(z, "end")
    return out


def enum_break(n, xs, at):
    out = None
    for _ in range(n):
        e = enumerate(xs)
        for i, x in e:
            if i == at:
                break
        out = list(e)
    return out


def zip_break(n, xs, ys, at):
    out = None
    for _ in range(n):
        z = zip(xs, ys)
        k = 0
        for a, b in z:
            if k == at:
                break
            k += 1
        out = list(z)
    return out


class Counted:
    live = 0

    def __init__(self, v):
        self.v = v
        Counted.live += 1

    def __del__(self):
        Counted.live -= 1


class Pairs(unittest.TestCase):
    def test_enumerate_gives_each_index_and_item(self):
        for n in SIZES:
            for xs in ([], [7], [1, 2, 3], list(range(40)), (), (5,), tuple("abcd"),
                       ["a", None, 2.5, (1, 2), [3]]):
                with self.subTest(n=n, xs=xs):
                    self.assertEqual(enum_pairs(n, xs), list(enumerate(list(xs))))

    def test_enumerate_items_are_the_sequences_own(self):
        xs = [object(), [1], "text" * 3, (1, 2)]
        for n in SIZES:
            got = enum_pairs(n, xs)
            for (i, x), y in zip(got, xs):
                self.assertIs(x, y)
                self.assertIs(type(i), int)

    def test_enumerate_sums(self):
        xs = list(range(17))
        want = sum(i + x for i, x in enumerate(xs))
        for n in SIZES:
            self.assertEqual(enum_sum(n, xs), n * want)
            self.assertEqual(enum_sum(n, tuple(xs)), n * want)

    def test_enumerate_from_a_start(self):
        big = sys.maxsize - 2
        for n in SIZES:
            self.assertEqual(enum_from(n, "abc", 5), [(5, "a"), (6, "b"), (7, "c")])
            self.assertEqual(enum_from(n, [1, 2], -1), [(-1, 1), (0, 2)])
            self.assertEqual(
                enum_from(n, [0, 1, 2, 3, 4], big),
                [(big, 0), (big + 1, 1), (big + 2, 2), (big + 3, 3), (big + 4, 4)],
            )

    def test_enumerate_bound_whole(self):
        for n in SIZES:
            got = enum_whole(n, ["a", "b", "c"])
            self.assertEqual(got, [(0, "a"), (1, "b"), (2, "c")])
            self.assertEqual(len({id(t) for t in got}), 3)

    def test_enumerate_with_a_nested_target(self):
        pairs = [(1, 2), (3, 4), [5, 6], "ab"]
        for n in SIZES:
            self.assertEqual(
                enum_nested(n, pairs),
                [(0, 1, 2), (1, 3, 4), (2, 5, 6), (3, "a", "b")],
            )

    def test_enumerate_of_a_temporary(self):
        for n in SIZES:
            self.assertEqual(enum_of(n, lambda: [4, 5, 6]), [(0, 4), (1, 5), (2, 6)])
            self.assertEqual(enum_of(n, lambda: (4, 5)), [(0, 4), (1, 5)])
            self.assertEqual(enum_of(n, lambda: []), [])

    def test_zip_gives_each_pair(self):
        kinds = ([], [1], [1, 2, 3], list(range(40)), (), (9,), tuple("abcdef"))
        for n in SIZES:
            for xs in kinds:
                for ys in kinds:
                    with self.subTest(n=n, xs=xs, ys=ys):
                        self.assertEqual(zip_pairs(n, xs, ys), list(zip(list(xs), list(ys))))

    def test_zip_of_one_sequence_twice(self):
        xs = [1, 2, 3, 4]
        for n in SIZES:
            self.assertEqual(zip_pairs(n, xs, xs), [(1, 1), (2, 2), (3, 3), (4, 4)])
            self.assertEqual(zip_sum(n, xs, xs), n * 30)

    def test_zip_items_are_the_sequences_own(self):
        xs = [object(), [1], "text" * 3]
        ys = ([2], object(), 3.5)
        for n in SIZES:
            got = zip_pairs(n, xs, ys)
            for (a, b), x, y in zip(got, xs, ys):
                self.assertIs(a, x)
                self.assertIs(b, y)

    def test_zip_of_temporaries(self):
        for n in SIZES:
            self.assertEqual(
                zip_of(n, lambda: [1, 2, 3], lambda: ("a", "b")), [(1, "a"), (2, "b")]
            )
            self.assertEqual(zip_of(n, lambda: [], lambda: [1]), [])

    def test_strict_zip_compares_lengths(self):
        for n in SIZES:
            self.assertEqual(zip_strict(n, [1, 2, 3], [4, 5, 6]), 3 * n)
            self.assertEqual(zip_strict(n, [1, 2, 3], [4, 5]), 1002 * n)
            self.assertEqual(zip_strict(n, [1], (4, 5)), 1001 * n)
            self.assertEqual(zip_strict(n, [], ()), 0)


class Ends(unittest.TestCase):
    def test_a_kept_enumerate_stays_exhausted(self):
        for n in SIZES:
            xs = [1, 2, 3]
            self.assertEqual(enum_held(n, xs), "end")
            e = enumerate(xs)
            for i, x in e:
                pass
            xs.append(4)
            self.assertEqual(next(e, "end"), "end")

    def test_a_kept_cursor_under_enumerate_is_exhausted(self):
        for n in SIZES:
            self.assertEqual(enum_over_held(n, [1, 2, 3]), "end")
            self.assertEqual(enum_over_held(n, (1, 2, 3)), "end")
            self.assertEqual(enum_over_held(n, []), "end")

    def test_zip_takes_one_more_from_its_first_source(self):
        for n in SIZES:
            self.assertEqual(zip_first_held(n, [1, 2, 3, 4, 5], [1, 2]), [4, 5])
            self.assertEqual(zip_first_held(n, [1, 2], [1, 2, 3]), [])
            self.assertEqual(zip_first_held(n, (1, 2, 3), ()), [2, 3])

    def test_a_kept_zip_stays_exhausted(self):
        for n in SIZES:
            self.assertEqual(zip_held(n, [1, 2], [3, 4, 5]), "end")
            self.assertEqual(zip_held(n, [1, 2, 3], (3,)), "end")

    def test_break_leaves_the_rest(self):
        for n in SIZES:
            self.assertEqual(enum_break(n, "abcde", 1), [(2, "c"), (3, "d"), (4, "e")])
            self.assertEqual(enum_break(n, [5, 6, 7], 2), [])
            self.assertEqual(zip_break(n, [1, 2, 3, 4], "wxyz", 1), [(3, "y"), (4, "z")])

    def test_a_list_that_grows_under_its_loop(self):
        def grow(n):
            out = None
            for _ in range(n):
                xs = [1, 2, 3]
                out = []
                for i, x in enumerate(xs):
                    if i < 3:
                        xs.append(x * 10)
                    out.append((i, x))
            return out

        def grow_zip(n):
            out = None
            for _ in range(n):
                xs = [1, 2]
                ys = [5, 6, 7, 8]
                out = []
                for a, b in zip(xs, ys):
                    if a < 3:
                        xs.append(a + 2)
                    out.append((a, b))
            return out

        for n in SIZES:
            self.assertEqual(
                grow(n), [(0, 1), (1, 2), (2, 3), (3, 10), (4, 20), (5, 30)]
            )
            self.assertEqual(grow_zip(n), [(1, 5), (2, 6), (3, 7), (4, 8)])

    def test_a_list_that_shrinks_under_its_loop(self):
        def shrink(n):
            out = None
            for _ in range(n):
                xs = [1, 2, 3, 4, 5, 6]
                out = []
                for i, x in enumerate(xs):
                    xs.pop()
                    out.append((i, x))
            return out

        def shrink_zip(n):
            out = None
            for _ in range(n):
                xs = [1, 2, 3, 4]
                ys = [5, 6, 7, 8]
                out = []
                for a, b in zip(xs, ys):
                    del ys[-1]
                    out.append((a, b))
            return out

        for n in SIZES:
            self.assertEqual(shrink(n), [(0, 1), (1, 2), (2, 3)])
            self.assertEqual(shrink_zip(n), [(1, 5), (2, 6)])

    def test_one_site_many_sources(self):
        def pairs(n, src):
            out = None
            for _ in range(n):
                out = []
                for i, x in src():
                    out.append((i, x))
            return out

        def gen():
            yield "g"
            yield "h"

        makers = (
            lambda: enumerate([1, 2]),
            lambda: enumerate((3, 4)),
            lambda: zip([1, 2], "ab"),
            lambda: zip((1, 2), [3, 4]),
            lambda: enumerate(gen()),
            lambda: {"k": 1}.items(),
            lambda: [(8, 9)],
            lambda: enumerate({7: 0}),
            lambda: zip(range(2), [5, 6]),
        )
        want = [list(m()) for m in makers]
        for n in (2, 300, 3000):
            for m, w in zip(makers, want):
                self.assertEqual(pairs(n, m), w)


class Lifetimes(unittest.TestCase):
    def test_items_die_with_their_temporary_sequence(self):
        def run(n):
            peak = 0
            for _ in range(n):
                for i, x in enumerate([Counted(1), Counted(2), Counted(3)]):
                    peak = max(peak, Counted.live)
                x = None
                if Counted.live:
                    return -1
            return peak

        def run_zip(n):
            peak = 0
            for _ in range(n):
                for a, b in zip([Counted(1), Counted(2)], (Counted(3), Counted(4))):
                    peak = max(peak, Counted.live)
                a = b = None
                if Counted.live:
                    return -1
            return peak

        for n in SIZES:
            Counted.live = 0
            self.assertEqual(run(n), 3)
            self.assertEqual(Counted.live, 0)
            self.assertEqual(run_zip(n), 4)
            self.assertEqual(Counted.live, 0)

    def test_the_sequence_outlives_its_loop(self):
        def run(n, xs, ys):
            t = 0
            for _ in range(n):
                for i, x in enumerate(xs):
                    t += x.v
                for a, b in zip(xs, ys):
                    t += a.v + b.v
            return t

        for n in SIZES:
            Counted.live = 0
            xs = [Counted(1), Counted(2)]
            ys = (Counted(3), Counted(4))
            self.assertEqual(run(n, xs, ys), n * 13)
            self.assertEqual(Counted.live, 4)
            self.assertEqual(sys.getrefcount(xs), sys.getrefcount(ys))
            del xs, ys
            self.assertEqual(Counted.live, 0)


if __name__ == "__main__":
    unittest.main()
