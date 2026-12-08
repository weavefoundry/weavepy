"""`int.from_bytes` in loops long enough to compile, over lists and
tuples of ints, a `map` over a Python function (`ipaddress`'s shape), a
generator, a subclass's `from_bytes`, and the errors: out-of-range and
non-int items, an exception raised by the mapped function, a bad byte
order."""

import enum
import ipaddress
import unittest

N = 3000


def octet(s):
    v = int(s, 10)
    if v > 255:
        raise ValueError(f"bad octet {s!r}")
    return v


class Sequences(unittest.TestCase):
    def test_list_and_tuple(self):
        xs = [192, 168, 1, 1]
        t = (1, 2, 3, 4, 5, 6, 7, 8, 9)
        for i in range(N):
            a = int.from_bytes(xs, "big")
            b = int.from_bytes(xs, "little")
            c = int.from_bytes(t)
            d = int.from_bytes([True, False], "big")
        self.assertEqual(a, 0xC0A80101)
        self.assertEqual(b, 0x0101A8C0)
        self.assertEqual(c, int.from_bytes(bytes(t), "big"))
        self.assertEqual(d, 256)
        self.assertEqual(int.from_bytes([255], "big", signed=True), -1)
        self.assertEqual(int.from_bytes([], "big"), 0)

    def test_errors(self):
        for i in range(N // 10):
            with self.assertRaises(ValueError):
                int.from_bytes([1, 256], "big")
            with self.assertRaises(ValueError):
                int.from_bytes((1, -1), "big")
            with self.assertRaises(TypeError):
                int.from_bytes([1, "2"], "big")
            with self.assertRaises(TypeError):
                int.from_bytes([1.0], "big")
            with self.assertRaises(ValueError):
                int.from_bytes([1, 2], "middle")

    def test_map_and_generator(self):
        parts = ["10", "0", "0", "1"]
        for i in range(N):
            v = int.from_bytes(map(octet, parts), "big")
            g = int.from_bytes((x for x in (1, 2)), "little")
        self.assertEqual(v, 0x0A000001)
        self.assertEqual(g, 0x0201)
        with self.assertRaises(ValueError) as cm:
            for i in range(N):
                int.from_bytes(map(octet, ["1", "300"] if i == N - 1 else parts), "big")
        self.assertIn("300", str(cm.exception))

    def test_subclass(self):
        class Small(enum.IntEnum):
            A = 1
            B = 258

        class MyInt(int):
            pass

        for i in range(N // 10):
            s = Small.from_bytes([1, 2], "big")
            m = MyInt.from_bytes(map(int, "12"), "big")
        self.assertIs(s, Small.B)
        self.assertIs(type(m), MyInt)
        self.assertEqual(m, 0x0102)

    def test_ipaddress(self):
        out = set()
        for i in range(N // 3):
            out.add(int(ipaddress.ip_address("192.168.1.1")))
        self.assertEqual(out, {0xC0A80101})
        with self.assertRaises(ValueError):
            ipaddress.ip_address("192.168.1.256")


if __name__ == "__main__":
    unittest.main()
