"""enumerate() and reversed() over every kind of iterable, in loops."""

import array
import collections
import types
import unittest


class SubList(list):
    pass


class SubDict(dict):
    pass


class SubStr(str):
    pass


class OwnIter(list):
    def __iter__(self):
        return iter("xy")


class ByIndex:
    def __init__(self, n):
        self.n = n

    def __getitem__(self, k):
        if k >= self.n:
            raise IndexError(k)
        return k * k


class Sized(ByIndex):
    def __len__(self):
        return self.n


class Steps:
    def __init__(self, n):
        self.n = n

    def __iter__(self):
        return self

    def __next__(self):
        if not self.n:
            raise StopIteration
        self.n -= 1
        return self.n


NT = collections.namedtuple("NT", "a b")


def numbered(xs):
    out = []
    for i, x in enumerate(xs):
        out.append((i, x))
    return out


def numbered_from(xs, n):
    out = []
    for i, x in enumerate(xs, n):
        out.append((i, x))
    return out


def paired(xs, ys):
    out = []
    for x, y in zip(xs, ys):
        out.append((x, y))
    return out


def back(xs):
    out = []
    for x in reversed(xs):
        out.append(x)
    return out


def first(xs):
    return next(iter(xs))


MAKERS = [
    lambda: [1, 2, 3],
    lambda: SubList([1, 2, 3]),
    lambda: OwnIter([1, 2, 3]),
    lambda: NT(1, 2),
    lambda: SubStr("abc"),
    lambda: SubDict(a=1, b=2),
    lambda: collections.OrderedDict(a=1, b=2),
    lambda: collections.Counter("aab"),
    lambda: collections.deque([1, 2, 3]),
    lambda: collections.deque([1, 2, 3, 4], 2),
    lambda: bytearray(b"abc"),
    lambda: memoryview(b"abc"),
    lambda: types.MappingProxyType({"a": 1, "b": 2}),
    lambda: {"a": 1}.items(),
    lambda: array.array("d", [1, 2]),
    lambda: ByIndex(4),
    lambda: Sized(4),
    lambda: Steps(3),
    lambda: collections.deque(),
    lambda: SubList(),
    lambda: Sized(0),
]


def items(make):
    out = []
    it = iter(make())
    while True:
        try:
            out.append(it.__next__())
        except StopIteration:
            return out


class NumberedAndReversedLoops(unittest.TestCase):
    def test_enumerate(self):
        for make in MAKERS:
            want = items(make)
            n = len(want)
            for _ in range(60):
                self.assertEqual(numbered(make()), list(zip(range(n), want)))
                self.assertEqual(
                    numbered_from(make(), 7),
                    list(zip(range(7, 7 + n), want)),
                )
                self.assertEqual(
                    paired(make(), make()), list(zip(want, want))
                )

    def test_first(self):
        for make in MAKERS[:-3]:
            want = items(make)[0]
            for _ in range(60):
                self.assertEqual(first(make()), want)

    def test_enumerate_is_an_enumerate(self):
        for make in MAKERS:
            e = enumerate(make(), 5)
            self.assertIs(type(e), enumerate)
            self.assertIs(iter(e), e)

    def test_reversed(self):
        for make in MAKERS:
            try:
                reversed(make())
            except TypeError:
                for _ in range(20):
                    with self.assertRaises(TypeError):
                        back(make())
                continue
            xs = make()
            if isinstance(xs, OwnIter):
                want = [3, 2, 1]
            else:
                want = items(make)[::-1]
            for _ in range(60):
                self.assertEqual(back(make()), want)

    def test_deque_changed_while_reversed(self):
        for _ in range(60):
            d = collections.deque([1, 2, 3])
            seen = []
            with self.assertRaises(RuntimeError):
                for x in reversed(d):
                    seen.append(x)
                    d.append(x)
            self.assertEqual(seen, [3])

    def test_reversed_proxy(self):
        d = {"a": 1, "b": 2}
        p = types.MappingProxyType(d)
        for _ in range(40):
            self.assertIs(type(reversed(p)), type(reversed(d)))
            self.assertEqual(back(p), ["b", "a"])
            self.assertEqual(back(memoryview(b"ab")), [98, 97])
        with self.assertRaises(RuntimeError):
            for k in reversed(p):
                d[k + "x"] = 1
        o = collections.OrderedDict(x=1, y=2)
        self.assertEqual(back(types.MappingProxyType(o)), ["y", "x"])

    def test_reversed_deque_resumes(self):
        for _ in range(40):
            d = collections.deque(range(5))
            d.popleft()
            it = reversed(d)
            self.assertEqual(next(it), 4)
            self.assertEqual([x for x in it], [3, 2, 1])
            self.assertEqual([x for x in it], [])

    def test_length_errors_in_reversed(self):
        class Bad(ByIndex):
            def __len__(self):
                raise KeyError("no")

        class Negative(ByIndex):
            def __len__(self):
                return -1

        for _ in range(40):
            self.assertEqual(back(Sized(3)), [4, 1, 0])
            with self.assertRaises(KeyError):
                back(Bad(3))
            with self.assertRaises(ValueError):
                back(Negative(3))

    def test_errors_past_an_index(self):
        class Fails(ByIndex):
            def __getitem__(self, k):
                if k == 2:
                    raise ZeroDivisionError
                return k

        for _ in range(40):
            seen = []
            with self.assertRaises(ZeroDivisionError):
                for i, x in enumerate(Fails(0)):
                    seen.append((i, x))
            self.assertEqual(seen, [(0, 0), (1, 1)])

    def test_methods_changed_later(self):
        class Box:
            def __getitem__(self, k):
                if k > 1:
                    raise IndexError
                return k

        for _ in range(40):
            self.assertEqual(numbered(Box()), [(0, 0), (1, 1)])
        Box.__iter__ = lambda self: iter("ab")
        for _ in range(40):
            self.assertEqual(numbered(Box()), [(0, "a"), (1, "b")])

        class Own(Steps):
            pass

        for _ in range(40):
            self.assertEqual(numbered(Own(2)), [(0, 1), (1, 0)])
        Own.__iter__ = lambda self: iter("ab")
        for _ in range(40):
            self.assertEqual(numbered(Own(2)), [(0, "a"), (1, "b")])


if __name__ == "__main__":
    unittest.main()
