"""Arrays: extended slices, arrays of characters, and what is refused."""

import array
import sys
import unittest
import warnings

NUMERIC = "bBhHiIlLqQfd"


def new(typecode, *args):
    with warnings.catch_warnings():
        warnings.simplefilter("ignore", DeprecationWarning)
        return array.array(typecode, *args)


def slices():
    ends = (None, -7, -3, -1, 0, 1, 2, 5, 9)
    for start in ends:
        for stop in ends:
            for step in (None, 1, 2, 3, 7, -1, -2, -5):
                yield slice(start, stop, step)


class ExtendedSlices(unittest.TestCase):
    def pairs(self):
        for typecode in NUMERIC:
            for n in (0, 1, 6):
                yield typecode, [type(new(typecode, [1])[0])(i) for i in range(n)]
        for typecode in "uw":
            for text in ("", "a", "a\xe9\u20acbcd"):
                yield typecode, list(text)

    def test_read_store_and_delete(self):
        for typecode, items in self.pairs():
            a = new(typecode, items)
            for s in slices():
                with self.subTest(typecode=typecode, items=items, slice=s):
                    self.assertEqual(a[s].tolist(), items[s])
                    self.assertEqual(a[s].typecode, typecode)
                    b, want = a[:], items[:]
                    put = b[s]
                    put.reverse()
                    b[s] = put
                    want[s] = items[s][::-1]
                    self.assertEqual(b.tolist(), want)
                    b, want = a[:], items[:]
                    del b[s], want[s]
                    self.assertEqual(b.tolist(), want)

    def test_store_of_itself(self):
        a = array.array("h", range(6))
        a[::-1] = a
        self.assertEqual(a.tolist(), [5, 4, 3, 2, 1, 0])
        a[:] = a
        self.assertEqual(a.tolist(), [5, 4, 3, 2, 1, 0])
        a[2:4] = a
        self.assertEqual(a.tolist(), [5, 4, 5, 4, 3, 2, 1, 0, 1, 0])

    def test_sizes(self):
        a = array.array("i", range(6))
        with self.assertRaisesRegex(
            ValueError, "array of size 2 to extended slice of size 3"
        ):
            a[::2] = array.array("i", [1, 2])
        self.assertEqual(a.tolist(), list(range(6)))
        # An empty array takes the items away.
        a[::2] = array.array("i")
        self.assertEqual(a.tolist(), [1, 3, 5])
        a[1:2] = array.array("i", [7, 8, 9])
        self.assertEqual(a.tolist(), [1, 7, 8, 9, 5])

    def test_only_an_array_goes_in_a_slice(self):
        a = array.array("i", range(4))
        for value in ([1], (1,), b"\0\0\0\0", range(1)):
            for s in (slice(0, 1), slice(None, None, 4)):
                with self.assertRaisesRegex(TypeError, "can only assign array"):
                    a[s] = value
        with self.assertRaises(TypeError):
            a[0:1] = array.array("I", [1])
        with self.assertRaises(TypeError):
            a[::2] = array.array("I", [1, 2])
        self.assertEqual(a.tolist(), list(range(4)))

    def test_while_a_view_is_out(self):
        for typecode, one in (("i", 1), ("w", "x")):
            a = array.array(typecode, [one] * 5)
            two = array.array(typecode, [one] * 2)
            resizes = [
                lambda: a.append(one),
                lambda: a.extend(two),
                lambda: a.insert(1, one),
                lambda: a.pop(),
                lambda: a.remove(one),
                lambda: a.clear(),
                lambda: a.frombytes(two.tobytes()),
                lambda: a.fromlist([one]),
                lambda: a.__delitem__(0),
                lambda: a.__delitem__(slice(0, 2)),
                lambda: a.__delitem__(slice(None, None, 2)),
                lambda: a.__setitem__(slice(0, 1), two),
                lambda: a.__iadd__(two),
                lambda: a.__imul__(3),
            ]
            with memoryview(a):
                for resize in resizes:
                    with self.assertRaisesRegex(
                        BufferError, "cannot resize an array that is exporting"
                    ):
                        resize()
                # What keeps the size is no matter.
                a[0:2] = two
                a[::4] = two
                a[0] = one
            self.assertEqual(len(a), 5)
            a.append(one)
            self.assertEqual(len(a), 6)


class Characters(unittest.TestCase):
    TEXT = "ab\xe9\u20acza"

    def test_items(self):
        for typecode in "uw":
            a = new(typecode, self.TEXT)
            for _ in range(3):
                self.assertEqual([a[i] for i in range(-6, 6)], list(self.TEXT * 2))
                self.assertEqual(list(a), list(self.TEXT))
                self.assertEqual(a.tolist(), list(self.TEXT))
            self.assertEqual(a.count("a"), 2)
            self.assertEqual(a.index("\u20ac"), 3)
            self.assertIn("z", a)
            self.assertNotIn("Z", a)
            self.assertNotIn(97, a)
            self.assertNotIn("ab", a)
            self.assertRaises(ValueError, a.index, "Z")
            a[1] = "\u4e2d"
            a.append("q")
            a.insert(0, "p")
            self.assertEqual(a.pop(1), "a")
            a.remove("z")
            a.reverse()
            self.assertEqual(a.tounicode(), "qa\u20ac\xe9\u4e2dp")

    def test_order(self):
        for typecode in "uw":
            a, b = new(typecode, "abc"), new(typecode, "abd")
            self.assertTrue(a < b and a <= b and b > a and b >= a and a != b)
            self.assertTrue(a == new(typecode, "abc") and a <= a[:])
            self.assertTrue(a[:2] < a and new(typecode) < a)
        # By code, not by byte.
        self.assertLess(array.array("w", "\xff"), array.array("w", "\u0100"))

    def test_construction(self):
        w = lambda *a: array.array("w", *a)
        for source in ("a\U0001f600", ["a", "\U0001f600"], ("a", "\U0001f600"),
                       w("a\U0001f600"), iter("a\U0001f600")):
            a = w(source)
            self.assertEqual(a.tounicode(), "a\U0001f600")
            self.assertEqual(a.itemsize, 4)
            self.assertEqual(a.buffer_info()[1], 2)
            self.assertEqual(memoryview(a).format, "w")
            self.assertEqual(repr(a), "array('w', 'a\U0001f600')")
        self.assertEqual(w().tolist(), [])
        self.assertEqual(w(b"a\0\0\0" if sys.byteorder == "little" else b"\0\0\0a"),
                         w("a"))
        self.assertRaises(ValueError, w, b"abc")
        for bad in ([1], ["ab"], [""], 5):
            self.assertRaises(TypeError, w, bad)

    def test_lone_surrogates(self):
        a = array.array("w", "\ud800a")
        for _ in range(3):
            self.assertEqual(a[0], "\ud800")
            self.assertEqual(list(a), ["\ud800", "a"])
            self.assertEqual(a[::-1].tolist(), ["a", "\ud800"])
            self.assertEqual(a, a[:])
        a[1] = "\udc00"
        self.assertEqual(a.tolist(), ["\ud800", "\udc00"])

    def test_refused_items(self):
        a = array.array("w", "abc")
        for bad, words in ((1, "not int"), ("", "a string of length 0"),
                           ("ab", "a string of length 2"), (None, "not NoneType")):
            for put in (a.append, lambda v: a.insert(0, v),
                        lambda v: a.__setitem__(0, v), lambda v: a.fromlist([v])):
                with self.assertRaisesRegex(TypeError, words):
                    put(bad)
        self.assertEqual(a.tounicode(), "abc")


class Refused(unittest.TestCase):
    def message(self, f, *args):
        with self.assertRaises((OverflowError, TypeError, IndexError)) as cm:
            f(*args)
        return type(cm.exception).__name__ + ": " + str(cm.exception)

    def test_numbers_out_of_range(self):
        big = "Python int too large to convert to C long"
        want = {
            ("b", 128): "signed char is greater than maximum",
            ("b", -129): "signed char is less than minimum",
            ("b", 70000): "signed short integer is greater than maximum",
            ("b", 1 << 70): big,
            ("B", 256): "unsigned byte integer is greater than maximum",
            ("B", -1): "unsigned byte integer is less than minimum",
            ("h", 32768): "signed short integer is greater than maximum",
            ("h", -32769): "signed short integer is less than minimum",
            ("H", 65536): "unsigned short is greater than maximum",
            ("H", -1): "unsigned short is less than minimum",
            ("H", 1 << 70): big,
            ("i", 1 << 70): big,
            ("I", -1): "can't convert negative value to unsigned int",
            ("L", -1): "can't convert negative value to unsigned int",
            ("Q", -1): "can't convert negative int to unsigned",
            ("Q", 1 << 64): "int too big to convert",
            ("q", 1 << 63): "int too big to convert",
            ("q", -(1 << 63) - 1): "int too big to convert",
        }
        for (typecode, value), words in want.items():
            a = array.array(typecode, [1, 2])
            puts = [a.append, lambda v: a.insert(0, v), lambda v: a.__setitem__(1, v),
                    lambda v: a.fromlist([v]), lambda v: a.extend([v]),
                    lambda v: array.array(typecode, [v])]
            for _ in range(3):
                for put in puts:
                    self.assertEqual(
                        self.message(put, value), "OverflowError: " + words
                    )
            self.assertEqual(a.tolist(), [1, 2])

    def test_largest_and_smallest(self):
        for typecode in "bhilq":
            bits = 8 * array.array(typecode).itemsize
            ends = [-(1 << (bits - 1)), (1 << (bits - 1)) - 1]
            self.assertEqual(array.array(typecode, ends).tolist(), ends)
            for v in (ends[0] - 1, ends[1] + 1):
                self.assertRaises(OverflowError, array.array(typecode).append, v)
        for typecode in "BHILQ":
            bits = 8 * array.array(typecode).itemsize
            ends = [0, 1 << (bits - 1), (1 << bits) - 1]
            self.assertEqual(array.array(typecode, ends).tolist(), ends)
            a = array.array(typecode, [1])
            for _ in range(3):
                a.append(ends[1])
                a[0] = ends[2]
            self.assertEqual(a.tolist(), [ends[2]] + [ends[1]] * 3)
            for v in (-1, ends[2] + 1):
                self.assertRaises(OverflowError, array.array(typecode).append, v)

    def test_a_float_too_large(self):
        a = array.array("f", [1e300, -1e300])
        a.append(1e300)
        a[0] = -1e300
        a.insert(1, 10**300)
        inf = float("inf")
        self.assertEqual(a.tolist(), [-inf, inf, -inf, inf])
        self.assertRaises(OverflowError, a.append, 10**400)

    def test_a_nan_is_found_nowhere(self):
        nan = float("nan")
        a = array.array("d", [nan, 1.0])
        self.assertRaises(ValueError, a.index, nan)
        self.assertRaises(ValueError, a.remove, nan)
        self.assertEqual(a.count(nan), 0)
        self.assertNotIn(nan, a)
        self.assertEqual(len(a), 2)

    def test_subscripts(self):
        a = array.array("i", [1, 2])
        for i in (2, -3):
            self.assertEqual(self.message(lambda: a[i]),
                             "IndexError: array index out of range")
            for bad in (1, "x", 1 << 70):
                self.assertEqual(self.message(a.__setitem__, i, bad),
                                 "IndexError: array assignment index out of range")
            self.assertEqual(self.message(a.__delitem__, i),
                             "IndexError: array assignment index out of range")
            self.assertEqual(self.message(a.pop, i),
                             "IndexError: pop index out of range")
        for i in ("a", 1.0, None):
            for f in (a.__getitem__, a.__delitem__, lambda i: a.__setitem__(i, 1)):
                self.assertEqual(self.message(f, i),
                                 "TypeError: array indices must be integers")

    def test_an_index_is_asked_once(self):
        asked = []

        class I:
            def __index__(self):
                asked.append("index")
                return 0

        class V:
            def __index__(self):
                asked.append("value")
                return 5

        a = array.array("i", [1, 2])
        a[I()] = V()
        self.assertEqual(asked, ["index", "value"])
        self.assertEqual(a.tolist(), [5, 2])

        class Shrinks:
            def __index__(self):
                a.clear()
                return 7

        with self.assertRaises(IndexError):
            a[1] = Shrinks()
        self.assertEqual(a.tolist(), [])


if __name__ == "__main__":
    unittest.main()
