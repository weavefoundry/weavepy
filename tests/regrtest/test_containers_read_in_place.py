"""Built-ins, loops, and displays over every kind of container.

What each of them takes from a container is what stepping its iterator by
hand gives, also for classes that change how they iterate, and for
containers that only the operation holds.
"""

import array
import collections
import types
import unittest

Pair = collections.namedtuple("Pair", "a b")


class Text(str):
    pass


class Items(list):
    pass


class Table(dict):
    pass


class Bag(set):
    pass


class Queue(collections.deque):
    pass


class Doubled(list):
    def __iter__(self):
        for x in list.__iter__(self):
            yield x
            yield x


class Shouting(str):
    def __iter__(self):
        return iter([c.upper() for c in str.__iter__(self)])


class Backward(collections.deque):
    def __iter__(self):
        return reversed(list(collections.deque.__iter__(self)))


class Indexed:
    def __init__(self, n):
        self.n = n

    def __getitem__(self, i):
        if i >= self.n:
            raise IndexError(i)
        return i * 10


class Rising(list):
    def __reversed__(self):
        return iter(["own"])


MAKERS = {
    "deque": lambda: collections.deque([3, 1, 2]),
    "empty deque": lambda: collections.deque(),
    "bounded deque": lambda: collections.deque([3, 1, 2], maxlen=2),
    "deque class": lambda: Queue([3, 1]),
    "array": lambda: array.array("i", [5, 4, 6]),
    "float array": lambda: array.array("d", [0.5, 2.5]),
    "ordered": lambda: collections.OrderedDict([("b", 1), ("a", 2)]),
    "counter": lambda: collections.Counter("abbccc"),
    "default": lambda: collections.defaultdict(int, x=1, y=2),
    "pair": lambda: Pair(8, 7),
    "text": lambda: Text("hello"),
    "wide text": lambda: Text("h\u00e9llo"),
    "items": lambda: Items([1, 2, 3]),
    "table": lambda: Table(p=1, q=2),
    "bag": lambda: Bag([4]),
    "bytes": lambda: b"xyz",
    "buffer": lambda: bytearray(b"cab"),
    "view": lambda: memoryview(b"bca"),
    "range": lambda: range(4),
    "big range": lambda: range(1 << 70, (1 << 70) + 3),
    "str": lambda: "abc",
    "set": lambda: {9},
    "frozen": lambda: frozenset([9]),
    "keys": lambda: {"k": 1, "l": 2}.keys(),
    "values": lambda: {"k": 1, "l": 2}.values(),
    "entries": lambda: {"k": 1, "l": 2}.items(),
    "proxy": lambda: types.MappingProxyType({"m": 1, "n": 2}),
    "doubled": lambda: Doubled([1, 2]),
    "shouting": lambda: Shouting("ab"),
    "backward": lambda: Backward([1, 2, 3]),
    "indexed": lambda: Indexed(3),
}


def by_hand(x):
    it = iter(x)
    out = []
    while True:
        try:
            out.append(next(it))
        except StopIteration:
            return out


def spread(*args):
    return args


def loop(x):
    return [v for v in x]


def numbered(x):
    out = []
    for i, v in enumerate(x):
        out.append((i, v))
    return out


def numbered_from(x):
    return list(enumerate(x, 5))


def zipped(x):
    out = []
    for a, b in zip(x, x):
        out.append((a, b))
    return out


def mapped(x):
    return list(map(type, x))


def kept(x):
    return list(filter(None, x))


def display(x):
    return [0, *x, 1]


def tuple_display(x):
    return (*x,)


def extended(x):
    out = [0]
    out.extend(x)
    return out


def grown(x):
    out = [0]
    out += x
    return out


def rest(x):
    first, *others = x
    return first, others


def last(x):
    *others, end = x
    return others, end


def stepped(x):
    return next(iter(x), "none")


class ReadTest(unittest.TestCase):
    ROUNDS = 90

    def each(self, f, want, skip=()):
        for name, make in MAKERS.items():
            if name in skip:
                continue
            x = make()
            items = by_hand(x)
            expected = want(items)
            with self.subTest(name=name, f=f.__name__):
                for _ in range(self.ROUNDS):
                    self.assertEqual(f(x), expected)
                self.assertEqual(f(make()), expected)
                self.assertEqual(by_hand(x), items)

    def test_loops(self):
        self.each(loop, lambda xs: xs)
        self.each(numbered, lambda xs: list(enumerate(xs)))
        self.each(
            numbered_from, lambda xs: [(i + 5, x) for i, x in enumerate(xs)]
        )
        self.each(zipped, lambda xs: [(x, x) for x in xs])

    def test_adapters(self):
        self.each(mapped, lambda xs: [type(x) for x in xs])
        self.each(kept, lambda xs: [x for x in xs if x])
        self.each(stepped, lambda xs: xs[0] if xs else "none")

    def test_displays_and_calls(self):
        self.each(display, lambda xs: [0, *xs, 1])
        self.each(tuple_display, tuple)
        self.each(extended, lambda xs: [0] + xs)
        self.each(grown, lambda xs: [0] + xs)

        def called(x):
            return spread(*x)

        self.each(called, tuple)
        self.each(list, list)
        self.each(tuple, tuple)

    def test_unpacking(self):
        skip = ("empty deque",)
        self.each(rest, lambda xs: (xs[0], xs[1:]), skip)
        self.each(last, lambda xs: (xs[:-1], xs[-1]), skip)
        for _ in range(self.ROUNDS):
            with self.assertRaisesRegex(
                ValueError, r"not enough values to unpack \(expected at least"
            ):
                rest(collections.deque())
            with self.assertRaisesRegex(
                TypeError, "cannot unpack non-iterable int object"
            ):
                rest(5)

    def test_reversed(self):
        def back(x):
            return [v for v in reversed(x)]

        for name in (
            "deque", "empty deque", "bounded deque", "deque class", "array",
            "ordered", "counter", "default", "pair", "text", "wide text",
            "items", "table", "bytes", "buffer", "view", "range",
            "big range", "str", "keys", "values", "entries", "proxy",
        ):
            x = MAKERS[name]()
            expected = by_hand(x)[::-1]
            with self.subTest(name=name):
                for _ in range(self.ROUNDS):
                    self.assertEqual(back(x), expected)
                    self.assertEqual(list(reversed(x)), expected)
        own = Rising([1, 2])
        for _ in range(self.ROUNDS):
            self.assertEqual(back(own), ["own"])
            self.assertEqual(list(reversed(own)), ["own"])
            with self.assertRaises(TypeError):
                back({1, 2})

    def test_merges(self):
        def merged(x):
            return {"z": 0, **x}

        def named(**kw):
            return kw

        def passed(x):
            return named(**x)

        for name in ("ordered", "counter", "default", "table", "proxy"):
            x = MAKERS[name]()
            plain = {k: x[k] for k in x}
            with self.subTest(name=name):
                for _ in range(self.ROUNDS):
                    got = merged(x)
                    self.assertEqual(got, {"z": 0, **plain})
                    self.assertIs(type(got), dict)
                    self.assertEqual(passed(x), plain)
                    self.assertEqual(
                        {**x, **{"b": 9}}, {**plain, "b": 9}
                    )

    def test_bytes_of_containers(self):
        def packed(x):
            return bytes(x)

        for make in (
            lambda: collections.deque([1, 2, 255]),
            lambda: {7},
            lambda: frozenset([7]),
            lambda: Items([3, 4]),
            lambda: Pair(8, 7),
            lambda: {5: 1}.keys(),
            lambda: {5: 1},
        ):
            x = make()
            expected = b"".join(
                i.to_bytes(1, "little") for i in by_hand(x)
            )
            for _ in range(self.ROUNDS):
                self.assertEqual(packed(x), expected)

        class Own(list):
            def __bytes__(self):
                return b"own"

        own = Own([1])
        for _ in range(self.ROUNDS):
            self.assertEqual(packed(own), b"own")
            with self.assertRaises(ValueError):
                packed({256})
            with self.assertRaises(TypeError):
                packed(collections.deque(["a"]))

    def test_changes_during_a_loop(self):
        def grows(d):
            for x in d:
                d.append(x)

        def numbered_growth(d):
            for i, x in enumerate(d):
                d.append(x)

        for _ in range(self.ROUNDS):
            for f in grows, numbered_growth:
                d = collections.deque([1, 2])
                with self.assertRaises(RuntimeError):
                    f(d)
                self.assertEqual(len(d), 3)

    def test_order_of_finalizers(self):
        log = []

        class Loud:
            def __init__(self, n):
                self.n = n

            def __del__(self):
                log.append(self.n)

        def run(kind):
            for i, x in enumerate(kind([Loud(1), Loud(2)])):
                log.append(-x.n)
            del x
            log.append("end")

        def spread_out():
            first, *others = collections.deque([Loud(1), Loud(2)])
            log.append("bound")
            del first
            log.append("second")
            del others
            log.append("end")

        for _ in range(self.ROUNDS):
            log.clear()
            spread_out()
            self.assertEqual(log, ["bound", 1, "second", 2, "end"])
            for kind in list, tuple, collections.deque:
                log.clear()
                run(kind)
                self.assertEqual(
                    sorted(map(str, log)), ["-1", "-2", "1", "2", "end"]
                )


if __name__ == "__main__":
    unittest.main()
