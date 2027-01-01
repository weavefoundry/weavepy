"""Set methods whose arguments aren't sets, by a slow model of each; deques
made of and drained by every kind of source; numbers in memoryviews; and
codecs that don't exist."""

import array
import collections
import itertools
import random
import unittest


class S(set):
    pass


class F(frozenset):
    pass


class Loud:
    """Equal to an int, in Python."""

    def __init__(self, n):
        self.n = n

    def __hash__(self):
        return hash(self.n)

    def __eq__(self, other):
        return self.n == getattr(other, "n", other)


def sources(items):
    """`items` (which may repeat) as sources of many kinds."""
    yield "list", lambda: list(items)
    yield "tuple", lambda: tuple(items)
    yield "deque", lambda: collections.deque(items)
    yield "deque with a start", lambda: shifted(items)
    yield "dict", lambda: dict.fromkeys(items)
    yield "keys", lambda: dict.fromkeys(items).keys()
    yield "values", lambda: dict(enumerate(items)).values()
    yield "generator", lambda: (x for x in items)
    yield "iterator", lambda: iter(list(items))
    yield "set", lambda: set(items)
    yield "frozenset", lambda: frozenset(items)
    if all(type(x) is int and 0 <= x < 256 for x in items):
        yield "bytes", lambda: bytes(items)
        yield "bytearray", lambda: bytearray(items)
        yield "array", lambda: array.array("i", items)
        yield "view", lambda: memoryview(array.array("h", items))
    if all(type(x) is str and len(x) == 1 for x in items):
        yield "str", lambda: "".join(items)


def shifted(items):
    d = collections.deque([None] * 3)
    d.extend(items)
    for _ in range(3):
        d.popleft()
    return d


POOLS = [
    [0, 1, 2, 3, 4, 5, 6, 7, 200],
    list("abcdefg"),
    ["\xe9", "\u4e2d", "a", "b", "\U0001f600"],
    [1, True, 1.0, 2, 2.0, 0, False, 0.0, "1"],
    [(1, 2), (1.0, 2), "x", None, 3.5, b"y", 10 ** 30],
    [Loud(1), 1, 2, Loud(2), Loud(3), 4],
]


def has(items, x):
    return any(x is y or x == y for y in items)


def distinct(items):
    out = []
    for x in items:
        if not has(out, x):
            out.append(x)
    return out


class SetMethods(unittest.TestCase):
    def check(self, got, want, *what):
        self.assertEqual(len(got), len(want), what)
        for x in want:
            self.assertTrue(has(got, x), what)

    def test_by_a_model(self):
        r = random.Random(3)
        for _ in range(250):
            pool = r.choice(POOLS)
            mine = [r.choice(pool) for _ in range(r.randrange(7))]
            more = [r.choice(pool) for _ in range(r.randrange(9))]
            a, b = distinct(mine), distinct(more)
            both = [x for x in a if has(b, x)]
            only = [x for x in a if not has(b, x)]
            new = [x for x in b if not has(a, x)]
            for cls in (set, frozenset, S, F):
                base = frozenset if issubclass(cls, frozenset) else set
                for kind, make in sources(more):
                    s = cls(mine)
                    what = (cls, kind, mine, more)
                    for name, want in (
                        ("intersection", both), ("difference", only),
                        ("symmetric_difference", only + new),
                        ("union", a + new),
                    ):
                        got = getattr(s, name)(make())
                        self.check(got, want, name, *what)
                        self.assertIs(type(got), base)
                    self.assertIs(s.issubset(make()), not only, what)
                    self.assertIs(s.issuperset(make()), not new, what)
                    self.assertIs(s.isdisjoint(make()), not both, what)
                    self.check(s, a, "itself", *what)
                    if base is frozenset:
                        continue
                    for name, want in (
                        ("intersection_update", both),
                        ("difference_update", only),
                        ("symmetric_difference_update", only + new),
                        ("update", a + new),
                    ):
                        s = cls(mine)
                        self.assertIsNone(getattr(s, name)(make()))
                        self.check(s, want, name, *what)

    def test_which_of_two_equal_items(self):
        for source in ([1.0, 1], (1.0, 1), collections.deque([1.0, 1])):
            (x,) = {1}.intersection(source)
            self.assertIs(type(x), float)
            (x,) = {1, 2}.difference([2.0])
            self.assertIs(type(x), int)
            (x,) = {5}.symmetric_difference([5, 1.0, 1])
            self.assertIs(type(x), float)

    def test_several_sources(self):
        s = set(range(50))
        self.assertEqual(
            s.difference(range(10), [11, 12], {13: 0}, bytes([14]), {15}),
            {10, *range(16, 50)})
        self.assertEqual(s.difference([1000], "abc", ()), s)
        self.assertIsNot(s.difference([]), s)
        self.assertEqual(
            frozenset("abc").difference("a", ["b"]), frozenset("c"))

    def test_items_without_a_hash(self):
        for make in (list, tuple, collections.deque):
            for name in ("difference", "symmetric_difference",
                         "intersection", "issubset", "issuperset",
                         "difference_update"):
                method = getattr({1, 2}, name)
                with self.assertRaises(TypeError, msg=name):
                    method(make([1, [], 2]))

    def test_no_more_is_read_than_needed(self):
        self.assertTrue({1}.issubset([1, []]))
        self.assertEqual({1}.intersection([1, []]), {1})
        self.assertFalse({1}.issuperset([2, []]))
        it = iter([1, 2, 3])
        self.assertTrue({1, 2}.issubset(it))
        self.assertEqual(next(it), 3)
        self.assertRaises(TypeError, set().issubset, [[]])
        self.assertRaises(TypeError, set().intersection, [[]])

    def test_what_goes_finds_the_set_done(self):
        seen = []

        class Key:
            def __init__(self, n):
                self.n = n

            def __hash__(self):
                return self.n

            def __eq__(self, other):
                return isinstance(other, Key) and self.n == other.n

            def __del__(self):
                seen.append((self.n, len(s)))

        s = {Key(1), Key(2), Key(3)}
        probe = [Key(1), Key(2)]
        s.difference_update(probe)
        self.assertEqual([n for n, _ in seen], [1, 2])
        del probe
        s.clear()


class Deques(unittest.TestCase):
    def kinds(self, items):
        yield from sources(items)
        yield "range", lambda: range(len(items))
        yield "items", lambda: dict(enumerate(items)).items()
        yield "adapter", lambda: map(str, items)
        yield "reversed", lambda: reversed(items)

    def test_made_and_extended(self):
        for items in ([], [1, 2, 3], list("abcde"), [None] * 20):
            for kind, make in self.kinds(items):
                want = list(make())
                for bound in (None, 0, 1, 3, 100):
                    what = (kind, items, bound)
                    last = want if bound is None else (
                        want[-bound:] if bound else [])
                    d = collections.deque(make(), bound)
                    self.assertEqual(list(d), last, what)
                    d = collections.deque(["x"], bound)
                    d.extend(make())
                    both = ["x"] + want
                    self.assertEqual(
                        list(d), both if bound is None else
                        both[-bound:] if bound else [], what)
                    d = collections.deque(["x"], bound)
                    d.extendleft(make())
                    both = want[::-1] + ["x"]
                    self.assertEqual(
                        list(d), both if bound is None else both[:bound],
                        what)
                    self.assertEqual(d.maxlen, bound)

    def test_lists_extended_by_deques(self):
        for source in (collections.deque("abc"), shifted("abc"),
                       collections.deque("xabc", 3)):
            items = [0]
            items.extend(source)
            self.assertEqual(items, [0, "a", "b", "c"])
            items += source
            self.assertEqual(len(items), 7)
        items = []
        items.extend(array.array("d", [1, 2]))
        self.assertEqual(items, [1.0, 2.0])

    def test_drained_iterators_stay_ended(self):
        items = [1, 2, 3]
        table = dict.fromkeys(items)
        for make in (
            lambda: iter(items), lambda: iter(tuple(items)),
            lambda: iter("abc"), lambda: iter("\xe9\u4e2d"),
            lambda: iter(b"abc"), lambda: iter(bytearray(b"abc")),
            lambda: iter(range(3)), lambda: iter(range(9, 0, -4)),
            lambda: iter(range(2 ** 63 - 5, 2 ** 63 - 1, 3)),
            lambda: iter(range(10 ** 30, 10 ** 30 + 3)),
            lambda: iter(table), lambda: iter(table.items()),
            lambda: reversed(table), lambda: iter(set(items)),
            lambda: iter(frozenset(items)), lambda: reversed(items),
            lambda: enumerate(items), lambda: zip(items, "ab"),
            lambda: map(str, items), lambda: filter(None, items),
            lambda: itertools.islice(itertools.count(), 5),
            lambda: itertools.chain(items, table),
            lambda: iter(collections.deque(items)),
            lambda: (x for x in items), lambda: iter(array.array("b", items)),
            lambda: itertools.groupby(items),
            lambda: iter(items.copy, None) if 0 else iter(items),
        ):
            for started in (False, True):
                it = make()
                if started:
                    next(it)
                self.assertEqual(
                    len(collections.deque(it, maxlen=0)), 0)
                self.assertEqual(list(it), [])
                self.assertRaises(StopIteration, next, it)

    def test_the_consume_recipe(self):
        it = iter(range(10 ** 4))
        next(itertools.islice(it, 7, 7), None)
        self.assertEqual(next(it), 7)
        collections.deque(it, maxlen=0)
        self.assertEqual(list(it), [])

    def test_a_list_that_grows_after(self):
        items = [1, 2]
        it = iter(items)
        collections.deque(it, maxlen=0)
        items.append(3)
        self.assertEqual(list(it), [])

    def test_errors_while_draining(self):
        def gen():
            yield 1
            raise KeyError("x")

        it = gen()
        self.assertRaises(KeyError, collections.deque, it, 0)
        self.assertEqual(list(it), [])
        table = {1: 1, 2: 2}
        it = iter(table)
        next(it)
        table[3] = 3
        self.assertRaises(RuntimeError, collections.deque, it, 0)

    def test_what_is_drained_goes_at_once(self):
        alive = []

        class Item:
            def __init__(self):
                alive.append(1)

            def __del__(self):
                alive.pop()

        most = 0

        def gen():
            nonlocal most
            for _ in range(200):
                yield Item()
                most = max(most, len(alive))

        collections.deque(gen(), maxlen=0)
        self.assertEqual(alive, [])
        self.assertLessEqual(most, 2)


class Views(unittest.TestCase):
    def test_numbers(self):
        for code in "bBhHiIlLqQfd":
            values = [0, 1, 2, 100, 5, 7]
            if code.islower():
                values.append(-3)
            if code == "Q":
                values.append(2 ** 64 - 1)
            a = array.array(code, values)
            for view in (memoryview(a), memoryview(bytes(a)).cast("B")
                         .cast(code)):
                self.assertEqual(view.tolist(), values)
                self.assertEqual(
                    [type(x) for x in view.tolist()],
                    [type(x) for x in a])
                self.assertEqual(view[::-1].tolist(), values[::-1])
                self.assertEqual(view[1::2].tolist(), values[1::2])
                self.assertEqual(view[3:3].tolist(), [])
                self.assertEqual(list(view), values)
                self.assertTrue(view == memoryview(a))
                self.assertTrue(view[::-1] == memoryview(
                    array.array(code, values[::-1])))
                self.assertFalse(view[::-1] == view)
                self.assertFalse(view[1:] == view)
                self.assertTrue(view == a)

    def test_kinds_that_differ(self):
        ints = memoryview(array.array("i", [1, 2, 3]))
        self.assertTrue(ints == memoryview(array.array("d", [1, 2, 3])))
        self.assertTrue(ints == memoryview(array.array("q", [1, 2, 3])))
        self.assertFalse(ints == memoryview(array.array("d", [1, 2, 3.5])))
        nan = memoryview(array.array("d", [float("nan")]))
        self.assertFalse(nan == nan[:])
        self.assertTrue(memoryview(array.array("d", [0.0]))
                        == memoryview(array.array("d", [-0.0])))

    def test_more_dimensions(self):
        a = memoryview(bytes(range(12))).cast("B", [3, 4])
        self.assertEqual(
            a.tolist(), [[0, 1, 2, 3], [4, 5, 6, 7], [8, 9, 10, 11]])
        b = memoryview(bytearray(range(12))).cast("B", [3, 4])
        self.assertTrue(a == b)
        self.assertFalse(a == memoryview(bytes(range(12))))


class Codecs(unittest.TestCase):
    def test_a_codec_that_comes_later(self):
        import codecs
        for _ in range(3):
            with self.assertRaisesRegex(
                    LookupError, "unknown encoding: no-such-codec"):
                "a".encode("no-such-codec")
            self.assertRaises(LookupError, b"a".decode, "no-such-codec")

        def search(name):
            if name == "no_such_codec":
                return codecs.lookup("latin-1")

        codecs.register(search)
        try:
            self.assertEqual("\xe9".encode("no-such-codec"), b"\xe9")
        finally:
            codecs.unregister(search)
        self.assertRaises(LookupError, "a".encode, "no-such-codec")


if __name__ == "__main__":
    unittest.main()
