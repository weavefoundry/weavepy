"""bytes(), bytearray(), set(), and int() of objects of every kind."""

import array
import collections
import enum
import unittest


class SubList(list):
    pass


class SubStr(str):
    pass


class WithBytes(list):
    def __bytes__(self):
        return b"own"


class WithIndex(list):
    def __index__(self):
        return 3


class Number(enum.IntEnum):
    TWO = 2


class OwnIndex(int):
    def __index__(self):
        return 1


class Reversing(list):
    def __iter__(self):
        return iter([9, 8])


NT = collections.namedtuple("NT", "a b")


def made(kind, x):
    try:
        return kind(x)
    except (TypeError, ValueError) as e:
        return type(e).__name__, str(e)


CASES = [
    (SubList([1, 2]), b"\x01\x02"),
    (NT(3, 4), b"\x03\x04"),
    (WithBytes([1]), b"own"),
    (WithIndex([1]), b"\0\0\0"),
    (Reversing([1]), b"\x09\x08"),
    (Number.TWO, b"\0\0"),
    (OwnIndex(2), b"\0\0"),
    ({5}, b"\x05"),
    (frozenset([6]), b"\x06"),
    ({7: 1, 8: 2}, b"\x07\x08"),
    ({1: 7}.values(), b"\x07"),
    (collections.deque([1, 2], 5), b"\x01\x02"),
    (collections.OrderedDict([(4, 1), (3, 1)]), b"\x04\x03"),
    (array.array("h", [1]), array.array("h", [1]).tobytes()),
    (SubList([True]), b"\x01"),
    (SubList([Number.TWO]), b"\x02"),
]


class BytesAndIntsFromObjects(unittest.TestCase):
    def test_bytes(self):
        for x, want in CASES:
            for _ in range(60):
                got = made(bytes, x)
                self.assertEqual(got, want)
                self.assertIs(type(got), bytes)

    def test_bytearray(self):
        for x, want in CASES:
            if isinstance(x, WithBytes):
                want = b"\x01"
            for _ in range(60):
                got = made(bytearray, x)
                self.assertEqual(got, want)
                self.assertIs(type(got), bytearray)

    def test_refused(self):
        low = ("ValueError", "bytes must be in range(0, 256)")
        for _ in range(60):
            self.assertEqual(made(bytes, SubList([256])), low)
            self.assertEqual(made(bytes, SubList([-1])), low)
            self.assertEqual(made(bytes, {1 << 70}), low)
            self.assertEqual(
                made(bytes, SubStr("abc")),
                ("TypeError", "string argument without an encoding"),
            )
            self.assertEqual(
                made(bytes, SubList(["a"])),
                (
                    "TypeError",
                    "'str' object cannot be interpreted as an integer",
                ),
            )

    def test_method_added_later(self):
        class Later(list):
            pass

        for _ in range(60):
            self.assertEqual(made(bytes, Later([1])), b"\x01")
        Later.__bytes__ = lambda self: b"late"
        for _ in range(60):
            self.assertEqual(made(bytes, Later([1])), b"late")

    def test_set_of_bytes(self):
        for _ in range(60):
            self.assertEqual(made(set, b"abca"), {97, 98, 99})
            self.assertEqual(made(frozenset, b"aa"), frozenset([97]))
            self.assertEqual(made(set, b""), set())
            self.assertEqual(len(made(set, bytes(range(200)))), 200)

    def test_set_of_containers(self):
        D = collections.deque
        for _ in range(60):
            self.assertEqual(made(set, D([3, 1, 3])), {1, 3})
            self.assertEqual(made(set, D(range(100))), set(range(100)))
            self.assertEqual(made(set, bytearray(b"aba")), {97, 98})
            self.assertEqual(made(frozenset, memoryview(b"aba")), {97, 98})
            self.assertEqual(made(set, array.array("d", [1, 1])), {1.0})
            self.assertEqual(made(set, collections.OrderedDict(a=1)), {"a"})
            self.assertEqual(made(set, Reversing([1])), {8, 9})
            self.assertEqual(
                made(set, D([[]]))[0],
                "TypeError",
            )

    def test_set_of_released_view(self):
        v = memoryview(b"abc")
        v.release()
        for _ in range(40):
            self.assertEqual(made(set, v)[0], "ValueError")

    def test_int_of_int(self):
        for v in (0, True, 1 << 80, -(1 << 80), (1 << 63) - 1, 1 << 63):
            for _ in range(60):
                got = made(int, v)
                self.assertEqual(got, v)
                self.assertIs(type(got), int)


if __name__ == "__main__":
    unittest.main()
