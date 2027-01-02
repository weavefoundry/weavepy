"""Hot-loop paths for container methods read as values and for a few
bytes and str methods.

`d.__getitem__` and the other container dunders read in compiled code
must bind as the full read binds them; `map(d.__getitem__, xs)` must
call a subclass's `__missing__` for a miss, in order, and raise what the
lookup raises; `b.endswith(tuple)` must reject a tuple item that isn't
bytes-like and accept other buffers; `s.expandtabs()` must keep its
columns across tabs, newlines and tab sizes.
"""

import unittest


class Quoter(dict):
    def __init__(self):
        self.missed = []

    def __missing__(self, b):
        self.missed.append(b)
        r = chr(b) if b < 128 else "%{:02X}".format(b)
        self[b] = r
        return r


class Key:
    def __hash__(self):
        return hash(1)

    def __eq__(self, other):
        return other == 1


def reads(x):
    return (x.__contains__, x.__len__, x.__iter__)


class ContainerDunderLanes(unittest.TestCase):
    def test_bound_dunders(self):
        d, lst, st, s = {"a": 1}, [1, 2], {3}, "ab"
        for _ in range(3000):
            g = d.__getitem__
            self.assertEqual(g("a"), 1)
            self.assertIs(g.__self__, d)
            self.assertEqual(lst.__getitem__(1), 2)
            d.__setitem__("b", 2)
            d.__delitem__("b")
            self.assertTrue(st.__contains__(3))
            self.assertEqual(s.__len__(), 2)
            for x in (d, lst, st, s):
                c, n, it = reads(x)
                self.assertIs(c.__self__, x)
                self.assertEqual(n(), len(x))
                self.assertEqual(list(it()), list(x))
        self.assertEqual(type(d.__getitem__).__name__, "builtin_function_or_method")

    def test_map_getitem(self):
        q = Quoter()
        for i in range(2000):
            data = bytes([97, 32, 47 + i % 3, 200])
            got = "".join(map(q.__getitem__, data))
            self.assertEqual(got, "".join(chr(b) if b < 128 else "%C8" for b in data))
        self.assertEqual(sorted(q.missed), [32, 47, 48, 49, 97, 200])
        plain = {1: "one", 2: "two"}
        for _ in range(500):
            self.assertEqual(list(map(plain.__getitem__, [1, 2, 1])), ["one", "two", "one"])
            with self.assertRaises(KeyError):
                list(map(plain.__getitem__, [1, 3]))
        odd = {Key(): "k", 2: "two"}
        self.assertEqual(list(map(odd.__getitem__, [1, 2])), ["k", "two"])
        it = iter([1, 2, 3])
        with self.assertRaises(KeyError):
            list(map(plain.__getitem__, it))
        self.assertEqual(list(it), [])

    def test_bytes_endswith_tuple(self):
        for i in range(3000):
            name = b"file%d.txt" % i
            self.assertTrue(name.endswith((b".py", b".txt")))
            self.assertFalse(name.endswith((b".py", b".c")))
            self.assertTrue(name.startswith((b"x", b"file")))
            self.assertTrue(name.endswith((bytearray(b"txt"), memoryview(b"t"))))
            self.assertTrue(bytearray(name).endswith((b".txt",)))
        self.assertTrue(b"a.txt".endswith((b".txt", "str")))
        with self.assertRaises(TypeError):
            b"a.txt".endswith(("str", b".txt"))
        with self.assertRaises(TypeError):
            b"a.txt".endswith((b".py", 1))
        self.assertFalse(b"abc".endswith(()))

    def test_expandtabs(self):
        cases = ["a\tb\tc", "\t", "ab\ncd\te", "x\r\ty", "no tabs", "é\tx", "a\t\tb"]
        for _ in range(1000):
            for t in cases:
                for size in (8, 4, 1, 0, -3):
                    want = "".join(_expand(t, size))
                    self.assertEqual(t.expandtabs(size), want)
                    self.assertEqual(t.expandtabs(tabsize=size), want)
                self.assertEqual(t.expandtabs(), "".join(_expand(t, 8)))
        with self.assertRaises(TypeError):
            "a".expandtabs(size=4)
        with self.assertRaises(TypeError):
            "a".expandtabs(4, tabsize=4)


def _expand(t, size):
    col = 0
    for ch in t:
        if ch == "\t":
            pad = size - col % size if size > 0 else 0
            col += pad
            yield " " * pad
        elif ch in "\r\n":
            col = 0
            yield ch
        else:
            col += 1
            yield ch


if __name__ == "__main__":
    unittest.main()
