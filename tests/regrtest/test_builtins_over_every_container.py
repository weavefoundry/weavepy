"""Built-in functions and adapters over containers of every kind give what
they give over a list of the same items, and ask objects for their truth
only where the objects have a say in it."""

import array
import collections
import functools
import itertools
import math
import operator
import pickle
import statistics
import struct
import unittest

Pair = collections.namedtuple("Pair", "a b")


class ListOf(list):
    pass


class TupleOf(tuple):
    pass


class DictOf(dict):
    pass


class Plain:
    pass


def containers(items):
    """The kinds that hold these items, each with the list they iterate as."""
    items = list(items)
    kinds = [items, tuple(items), ListOf(items), TupleOf(items),
             collections.deque(items), collections.UserList(items)]
    turned = collections.deque(items[1:] + items[:1])
    turned.rotate(1)
    kinds.append(turned)
    if len(set(map(repr, items))) == len(items):
        table = dict.fromkeys(items)
        kinds += [set(items), frozenset(items), table, table.keys(),
                  DictOf(table), dict(enumerate(items)).values(),
                  collections.OrderedDict(table), collections.Counter(items)]
    if all(type(v) is int for v in items):
        if all(abs(v) < 1 << 31 for v in items):
            kinds.append(array.array("q", items))
            kinds.append(memoryview(array.array("i", items)))
        if all(0 <= v < 256 for v in items):
            kinds += [bytes(items), bytearray(items), memoryview(bytes(items))]
        if items == list(range(len(items))):
            kinds.append(range(len(items)))
    elif all(type(v) is float for v in items):
        kinds.append(array.array("d", items))
    elif all(type(v) is str and len(v) == 1 for v in items):
        kinds.append("".join(items))
    return [(kind, list(kind)) for kind in kinds]


def outcome(call, *args):
    try:
        result = call(*args)
    except Exception as e:
        return type(e), str(e)
    return type(result), repr(result)


ITEMS = {
    "ints": range(100),
    "some ints": [5, -3, 12, 0, 2, 9],
    "bytes": [3, 1, 2, 250, 9],
    "floats": [0.1, 0.2, 0.3, 1e16, -1e16, 2.5],
    "mixed": [1, 2.5, 3, 10 ** 20, True],
    "big": [1 << 70, 2 << 70, -(3 << 70)],
    "letters": list("a\u00e9b\u4e2dz\U0001f600"),
    "words": ["ab", "", "cde"],
    "nones": [None, 0, ""],
    "tuples": [(1, 2), (), (3, 4)],
    "none": [],
}


class EveryContainer(unittest.TestCase):
    def check(self, call):
        for name, items in ITEMS.items():
            for kind, as_list in containers(items):
                with self.subTest(items=name, kind=type(kind).__name__):
                    self.assertEqual(outcome(call, kind), outcome(call, as_list))

    def test_folds(self):
        self.check(sum)
        self.check(lambda xs: sum(xs, 5))
        self.check(lambda xs: sum(xs, 0.5))
        self.check(lambda xs: sum(xs, 1 << 80))
        self.check(math.prod)
        self.check(lambda xs: math.prod(xs, start=3))
        self.check(lambda xs: math.prod(xs, start=0.5))
        self.check(math.fsum)
        self.check(any)
        self.check(all)
        self.check(lambda xs: functools.reduce(operator.add, xs))

    def test_products_from_a_start(self):
        for source in (iter([2, 3]), (v for v in [2, 3]), map(int, "23"),
                       collections.UserList([2, 3]), itertools.chain([2], [3])):
            self.assertEqual(math.prod(source, start=5), 30)
        self.assertEqual(math.prod((v for v in ()), start=5), 5)

    def test_means(self):
        for name in "ints", "some ints", "floats", "mixed", "none":
            for kind, as_list in containers(ITEMS[name]):
                with self.subTest(items=name, kind=type(kind).__name__):
                    self.assertEqual(outcome(statistics.fmean, kind),
                                     outcome(statistics.fmean, as_list))

    def test_adapters(self):
        for call in (
            itertools.pairwise,
            itertools.accumulate,
            lambda xs: itertools.batched(xs, 3),
            lambda xs: itertools.batched(xs, 2, strict=True),
            lambda xs: itertools.islice(xs, 2),
            lambda xs: itertools.islice(xs, 1, None, 2),
            lambda xs: itertools.islice(xs, 3, 90, 7),
            lambda xs: itertools.islice(xs, 0),
            lambda xs: itertools.chain(xs, [1], xs),
            lambda xs: itertools.chain.from_iterable([xs, xs]),
            lambda xs: filter(None, xs),
            lambda xs: filter(bool, xs),
            lambda xs: map(bool, xs),
            lambda xs: zip(xs, xs),
        ):
            self.check(lambda xs: list(call(xs)))
            self.check(lambda xs: tuple(call(xs)))

    def test_adapters_of_started_iterators(self):
        def started(xs, call):
            it = iter(xs)
            next(it, None)
            next(it, None)
            return list(call(it)), list(it)

        for call in (
            itertools.pairwise,
            lambda it: itertools.batched(it, 3),
            lambda it: itertools.islice(it, 1, 3),
            lambda it: itertools.chain(it, "end"),
            lambda it: filter(None, it),
        ):
            self.check(lambda xs: started(xs, call))

    def test_adapters_that_began(self):
        def began(xs, call):
            adapter = call(iter(xs))
            first = next(adapter, "none")
            return first, list(adapter), list(adapter)

        for call in (
            itertools.pairwise,
            itertools.accumulate,
            lambda it: itertools.batched(it, 3),
            lambda it: itertools.islice(it, 1, 50, 3),
            lambda it: itertools.chain(it, "end"),
        ):
            self.check(lambda xs: began(xs, call))

    def test_reversed_sources(self):
        xs = list(range(20))
        for call in (
            itertools.pairwise,
            itertools.accumulate,
            lambda it: itertools.batched(it, 3),
            lambda it: itertools.islice(it, 1, 9, 3),
            lambda it: itertools.chain(it, "end"),
        ):
            want = list(call(iter(xs[::-1])))
            self.assertEqual(list(call(reversed(xs))), want)
            self.assertEqual(list(call(reversed(collections.deque(xs)))), want)
            self.assertEqual(list(call(reversed(dict.fromkeys(xs)))), want)
            self.assertEqual(list(call(reversed(range(20)))), want)
            shrunk = list(xs)
            it = reversed(shrunk)
            del shrunk[5:]
            self.assertEqual(list(call(it)), list(call(iter([]))))

    def test_fromkeys(self):
        self.check(lambda xs: list(dict.fromkeys(xs, 7).items()))
        self.check(lambda xs: list(DictOf.fromkeys(xs, 7).items()))

    def test_deques(self):
        self.check(lambda xs: list(collections.deque(xs)))
        self.check(lambda xs: list(collections.deque(xs, 2)))
        self.check(lambda xs: list(collections.deque(xs, 0)))

        def both_ends(xs):
            d = collections.deque("ab", 5)
            d.extendleft(xs)
            d.extend(xs)
            return list(d)

        self.check(both_ends)
        for protocol in range(pickle.HIGHEST_PROTOCOL + 1):
            for items in ITEMS.values():
                d = collections.deque(items)
                again = pickle.loads(pickle.dumps(d, protocol))
                self.assertEqual(list(again), list(d))
                self.assertEqual(list(map(type, again)), list(map(type, d)))

    def test_parts(self):
        rows = [(1, 2, 3), [4, 5, 6], "xyz", b"\x07\x08\x09", Pair(10, 11),
                TupleOf((12, 13))]
        for i in 0, 1, -1:
            self.assertEqual(list(map(operator.itemgetter(i), rows)),
                             [row[i] for row in rows])
            self.assertEqual(list(map(lambda row: row[i], rows)),
                             [row[i] for row in rows])
        with self.assertRaises(IndexError):
            list(map(operator.itemgetter(2), rows))

        class Odd(tuple):
            def __getitem__(self, i):
                return "odd"

        self.assertEqual(list(map(operator.itemgetter(0), [Odd((1,)), (2,)])),
                         ["odd", 2])
        TupleOf.__getitem__ = lambda self, i: "late"
        try:
            self.assertEqual(list(map(operator.itemgetter(0), rows[-2:])),
                             [10, "late"])
        finally:
            del TupleOf.__getitem__


class Truth(unittest.TestCase):
    def ways(self, xs):
        truths = []
        for x in xs:
            truths.append(True if x else False)
        self.assertEqual(list(map(bool, xs)), truths)
        kept = [id(x) for x, truth in zip(xs, truths) if truth]
        self.assertEqual([id(x) for x in filter(None, xs)], kept)
        self.assertEqual([id(x) for x in filter(bool, xs)], kept)
        self.assertEqual([id(x) for x in filter(None, iter(tuple(xs)))], kept)
        self.assertEqual(any(xs), any(truths))
        self.assertEqual(all(xs), all(truths))
        self.assertEqual(any(collections.deque(xs)), any(truths))
        self.assertEqual(all(tuple(xs)), all(truths))
        for x, truth in zip(xs, truths):
            self.assertIs(any([x]), truth)
            self.assertIs(all((x,)), truth)
            self.assertIs(any({1: x}.values()), truth)
        return truths

    def test_values(self):
        class Meta(type):
            def __len__(cls):
                return 0

        class Empty(metaclass=Meta):
            pass

        class Int(int):
            pass

        self.assertEqual(
            self.ways([Plain(), Plain, Empty, Int(0), Int(3), TupleOf(),
                       TupleOf([0]), Pair(0, 0), ListOf(), ListOf([1]),
                       DictOf(), 1 << 90, 0j, 1j, len, self.ways, range(0),
                       range(2), set(), {1}, frozenset(), b"", bytearray(),
                       bytearray(b"a"), {}.keys(), {1: 1}.items(),
                       collections.deque(), collections.deque([1]), ...,
                       float("nan"), array.array("i"), iter(())]),
            [True, True, False, False, True, False, True, True, False, True,
             False, True, False, True, True, True, False, True, False, True,
             False, False, False, True, False, True, False, True, True, True,
             False, True])

    def test_classes_with_a_say(self):
        asked = []

        class Bool:
            def __init__(self, truth):
                self.truth = truth

            def __bool__(self):
                asked.append(self.truth)
                return self.truth

        class Len:
            def __init__(self, n):
                self.n = n

            def __len__(self):
                return self.n

        class LongList(list):
            def __len__(self):
                return 9

        class FalseInt(int):
            def __bool__(self):
                return False

        self.assertEqual(
            self.ways([Bool(False), Bool(True), Len(0), Len(2), LongList(),
                       FalseInt(5)]),
            [False, True, False, True, True, False])
        del asked[:]
        self.assertTrue(any([Bool(False), Bool(True), Bool(False)]))
        self.assertEqual(asked, [False, True])

    def test_a_say_that_comes_later(self):
        class Late:
            pass

        class LateList(list):
            pass

        xs = [Late(), LateList([1])]
        self.assertEqual(self.ways(xs), [True, True])
        Late.__bool__ = lambda self: False
        LateList.__len__ = lambda self: 0
        self.assertEqual(self.ways(xs), [False, False])
        del Late.__bool__, LateList.__len__
        self.assertEqual(self.ways(xs), [True, True])

    def test_truth_that_raises(self):
        class Bad:
            def __bool__(self):
                raise ZeroDivisionError

        released = memoryview(b"a")
        released.release()
        for bad, error in ((Bad(), ZeroDivisionError),
                           (NotImplemented, TypeError),
                           (released, ValueError)):
            for call in any, all:
                with self.assertRaises(error):
                    call([bad])
                with self.assertRaises(error):
                    call({1: bad}.values())
            with self.assertRaises(error):
                list(filter(None, [bad]))
            with self.assertRaises(error):
                list(map(bool, [bad]))

    def test_changes_while_asked(self):
        table = {1: 0, 2: 0, 3: 0}

        class Grows:
            def __bool__(self):
                table[len(table) + 1] = 0
                return False

        table[2] = Grows()
        with self.assertRaises(RuntimeError):
            any(table.values())

    def test_finalizers(self):
        gone = []

        class Dies(list):
            def __del__(self):
                gone.append(len(self))

        kept = list(filter(None, [Dies(), Dies([1]), Dies()]))
        self.assertEqual(len(kept), 1)
        del kept
        for _ in range(3):
            if len(gone) == 3:
                break
            import gc
            gc.collect()
        self.assertEqual(sorted(gone), [0, 0, 1])

    def test_sums_that_change_their_source(self):
        table = {}

        class Adds:
            def __init__(self, n):
                self.n = n

            def __add__(self, other):
                table[len(table) + 1] = 0
                return self

        table.update({1: Adds(1), 2: Adds(2), 3: Adds(3)})
        with self.assertRaises(RuntimeError):
            list(itertools.accumulate(table.values()))


class Arrays(unittest.TestCase):
    def test_made_from_every_kind(self):
        for name, items in ITEMS.items():
            for kind, as_list in containers(items):
                for code in "bBhHiIqQfd":
                    with self.subTest(items=name, kind=type(kind).__name__, code=code):
                        want = outcome(array.array, code, as_list)
                        if type(kind) is not str and not isinstance(
                                kind, (bytes, bytearray, memoryview)):
                            self.assertEqual(outcome(array.array, code, kind), want)

                        def extended(source):
                            a = array.array(code, [1])
                            try:
                                a.extend(source)
                            except Exception as e:
                                return type(e), str(e), a
                            return a

                        if type(kind) is not array.array:
                            self.assertEqual(repr(extended(kind)),
                                             repr(extended(as_list)))

    def test_extend_keeps_what_came_before(self):
        a = array.array("b", [1])
        with self.assertRaises(OverflowError):
            a.extend((2, 3, 1000, 4))
        self.assertEqual(a.tolist(), [1, 2, 3])
        with self.assertRaises(TypeError):
            a.extend({5: 0, "x": 0, 6: 0})
        self.assertEqual(a.tolist(), [1, 2, 3, 5])

    def test_pickles(self):
        for code in "bBhHiIlLqQfdw":
            items = list("ab\u00e9") if code == "w" else [0, 1, 100]
            a = array.array(code, items)
            for protocol in range(pickle.HIGHEST_PROTOCOL + 1):
                again = pickle.loads(pickle.dumps(a, protocol))
                self.assertEqual(again, a)
                self.assertEqual(again.typecode, code)

    def test_reconstructor(self):
        make = array._array_reconstructor
        # (Every format, from either kind of machine, into every code.)
        for number, fmt in enumerate(
                ["B", "b", "<H", ">H", "<h", ">h", "<I", ">I", "<i", ">i",
                 "<Q", ">Q", "<q", ">q", "<f", ">f", "<d", ">d"]):
            order = fmt[0] if len(fmt) == 2 else ""
            data = struct.pack("%s3%s" % (order, fmt[-1]), 1, 2, 100)
            for code in "bBhHiIlLqQfd":
                if fmt[-1] in "fd" and code not in "fd":
                    continue
                a = make(array.array, code, number, data)
                self.assertEqual(a, array.array("q", [1, 2, 100]))
                if fmt[-1] in "fd":
                    self.assertEqual(a.typecode, code)
                else:
                    # (One that holds ints of the format's own kind.)
                    self.assertEqual(a.itemsize, struct.calcsize(fmt))
                    self.assertEqual(a.typecode.islower(), fmt[-1].islower())
            if len(data) > 3:
                with self.assertRaises(ValueError):
                    make(array.array, "q", number, data[:-1])

        class Sub(array.array):
            def __init__(self, *args):
                self.seen = args

        again = make(Sub, "i", 8, struct.pack("<2i", 4, 5))
        self.assertIs(type(again), Sub)
        self.assertEqual(again.tolist(), [4, 5])
        self.assertFalse(hasattr(again, "seen"))

    def test_enumerate_drained_at_once(self):
        import array
        from collections import deque

        def run(src, start):
            e = enumerate(src, start)
            first = next(e)
            return first, list(e), list(e), e.__reduce__()[1][1]

        sources = [
            array.array("i", [5, 6, 7]), deque([5, 6, 7]), (5, 6, 7), [5, 6, 7],
            {5: 0, 6: 0, 7: 0}, range(5, 8), bytes([5, 6, 7]),
        ]
        for _ in range(100):
            for src in sources:
                self.assertEqual(
                    run(src, 3), ((3, 5), [(4, 6), (5, 7)], [], 6), type(src)
                )
        big = 2 ** 63 - 2
        for src in sources:
            self.assertEqual(
                list(enumerate(src, big)),
                [(big, 5), (big + 1, 6), (big + 2, 7)],
            )
        xs = array.array("i", [1])
        it = iter(xs)
        e = enumerate(it)
        self.assertEqual(list(e), [(0, 1)])
        self.assertEqual(list(it), [])

    def test_update_and_intersection_of_small_sources(self):
        import array
        from collections import deque

        big = set(range(500)) | {"a", "b"}
        for _ in range(60):
            s = set()
            s.update(array.array("d", [1.0, 1.5, 1.0]))
            s.update(deque([2, True, "x"]))
            self.assertEqual(s, {1, 1.5, 2, "x"})
            self.assertEqual(
                big.intersection(deque([3, 3.0, "b", 900, "b", 7])), {3, "b", 7}
            )
            self.assertIs(
                type(next(iter(big.intersection(deque([3.0, 3]))))), float
            )
        with self.assertRaises(TypeError):
            set().update(deque([1, []]))


if __name__ == "__main__":
    unittest.main()
