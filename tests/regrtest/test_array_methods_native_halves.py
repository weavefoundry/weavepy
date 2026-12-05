"""`array.array`'s `pop`, `insert`, `remove`, `extend`, `reverse`,
`count`, `index`, `tobytes`, `in`, `del` and `==` have native halves for
plain arguments, and a tuple builds an array natively; a multi-name
`operator.attrgetter` reads plain attributes without a frame. Each
matches the Python method, which still serves every other shape."""

import array
import operator
import unittest

N = 300


class Twice(array.array):
    def tolist(self):
        return [x * 2 for x in super().tolist()]


class Popping(unittest.TestCase):
    def test_pop_and_append(self):
        for code in "bBhHiIlLqQfd":
            a = array.array(code, range(10))
            for _ in range(N):
                a.append(7)
                last = a.pop()
            self.assertEqual(last, 7)
            self.assertEqual(a.tolist(), list(range(10)))
            self.assertEqual((a.pop(0), a.pop(-2), a.pop(3)), (0, 8, 4))
            self.assertEqual(a.tolist(), [1, 2, 3, 5, 6, 7, 9])
            self.assertIs(type(a.pop()), type(array.array(code, [1])[0]))

    def test_pop_errors(self):
        a = array.array("i", [1])
        a.pop()
        for _ in range(5):
            with self.assertRaises(IndexError):
                a.pop()
        a = array.array("i", [1, 2])
        for bad in (2, -3):
            with self.assertRaises(IndexError):
                a.pop(bad)
        with self.assertRaises(TypeError):
            a.pop("0")
        with self.assertRaises(TypeError):
            a.pop(0, 1)
        self.assertEqual(a.tolist(), [1, 2])

    def test_pop_big_unsigned(self):
        a = array.array("Q", [1, 2**64 - 1])
        self.assertEqual(a.pop(), 2**64 - 1)
        self.assertEqual(a.pop(), 1)

    def test_exported_buffer_refuses_resizes(self):
        a = array.array("i", [1, 2, 3])
        with memoryview(a):
            for op in (
                a.pop,
                lambda: a.insert(0, 9),
                lambda: a.remove(2),
                lambda: a.extend(array.array("i", [4])),
                lambda: a.__delitem__(0),
                lambda: a.__delitem__(slice(0, 1)),
            ):
                with self.assertRaises(BufferError):
                    op()
            a.reverse()
            self.assertEqual(a.tobytes(), array.array("i", [3, 2, 1]).tobytes())
        self.assertEqual(a.tolist(), [3, 2, 1])
        self.assertEqual(a.pop(), 1)


class InsertRemoveDelete(unittest.TestCase):
    def test_insert_positions(self):
        for _ in range(N // 10):
            a = array.array("i", [1, 2, 3])
            a.insert(0, 0)
            a.insert(10, 9)
            a.insert(-1, 8)
            a.insert(-100, -1)
            a.insert(2, 5)
        self.assertEqual(a.tolist(), [-1, 0, 5, 1, 2, 3, 8, 9])

    def test_insert_other_values(self):
        a = array.array("d", [1.0])
        a.insert(0, 2)
        a.insert(0, True)
        self.assertEqual(a.tolist(), [1.0, 2.0, 1.0])
        b = array.array("b", [1])
        for bad in (200, -200, 1.5, "x"):
            with self.assertRaises((OverflowError, TypeError)):
                b.insert(0, bad)
        self.assertEqual(b.tolist(), [1])

        class Idx:
            def __index__(self):
                return 1

        b.insert(Idx(), 7)
        self.assertEqual(b.tolist(), [1, 7])

    def test_remove(self):
        for _ in range(N // 10):
            a = array.array("i", [1, 2, 3, 2, 1])
            a.remove(2)
            a.remove(1)
        self.assertEqual(a.tolist(), [3, 2, 1])
        with self.assertRaises(ValueError):
            a.remove(9)
        f = array.array("d", [1.0, 2.5, 3.0])
        f.remove(1)
        f.remove(2.5)
        self.assertEqual(f.tolist(), [3.0])
        i = array.array("i", [1, 2])
        i.remove(2.0)
        i.remove(True)
        self.assertEqual(len(i), 0)

    def test_delete(self):
        for _ in range(N // 10):
            a = array.array("h", range(10))
            del a[0]
            del a[-1]
            del a[2:4]
            del a[100:]
            del a[5:2]
            del a[::2]
        self.assertEqual(a.tolist(), [2, 6, 8])
        for bad in (3, -4):
            with self.assertRaises(IndexError):
                del a[bad]
        with self.assertRaises(TypeError):
            del a["x"]

    def test_extend(self):
        for _ in range(N // 10):
            a = array.array("i", [1, 2])
            a.extend(array.array("i", [3]))
            a.extend(a)
            a.extend(a[:1])
            a.extend([7, 8])
            a.extend(iter((9,)))
        self.assertEqual(a.tolist(), [1, 2, 3, 1, 2, 3, 1, 7, 8, 9])
        with self.assertRaises(TypeError):
            a.extend(array.array("d", [1.0]))
        u = array.array("w", "ab")
        u.extend(array.array("w", "cd"))
        self.assertEqual(u.tounicode(), "abcd")

    def test_reverse(self):
        for code in "bBhHiIlLqQfd":
            for n in (0, 1, 2, 5, 6):
                a = array.array(code, range(n))
                a.reverse()
                self.assertEqual(a.tolist(), list(range(n))[::-1])
        u = array.array("w", "héllo")
        u.reverse()
        self.assertEqual(u.tounicode(), "olléh")


class Searching(unittest.TestCase):
    def test_contains(self):
        a = array.array("i", [1, 2, 3])
        f = array.array("d", [1.0, 2.5, float("nan")])
        hits = 0
        for _ in range(N):
            hits += 2 in a
            hits += 2.0 in a
            hits += True in a
            hits += 9 not in a
            hits += 2.5 in f
            hits += 1 in f
            hits += float("nan") not in f
            hits += "x" not in a
            hits += None not in a
        self.assertEqual(hits, 9 * N)
        self.assertIn(2**70, array.array("d", [2.0**70]))
        self.assertNotIn(2**53 + 1, array.array("d", [2.0**53]))

    def test_contains_asks_other_types(self):
        class Always:
            def __eq__(self, other):
                return True

        class Never:
            def __eq__(self, other):
                return False

        a = array.array("i", [1, 2, 3])
        for _ in range(N // 10):
            self.assertTrue(Always() in a)
            self.assertFalse(Never() in a)
        self.assertFalse(Always() in array.array("i"))

    def test_count_and_index(self):
        a = array.array("i", [1, 2, 3, 2, 1, 2])
        for _ in range(N):
            got = (a.count(2), a.count(9), a.count(2.0), a.index(2), a.index(3), a.index(1.0))
        self.assertEqual(got, (3, 0, 3, 1, 2, 0))
        self.assertEqual((a.index(2, 2), a.index(2, 4), a.index(1, -2)), (3, 5, 4))
        self.assertEqual(a.index(2, 0, 2), 1)
        for bad in (lambda: a.index(9), lambda: a.index(2, 6), lambda: a.index(3, 0, 2)):
            with self.assertRaises(ValueError):
                bad()
        self.assertEqual(array.array("Q", [2**64 - 1, 5]).index(5), 1)
        self.assertEqual(array.array("Q", [2**64 - 1, 5]).count(2**64 - 1), 1)

    def test_subclass_reads_its_buffer(self):
        # (As CPython's C methods do: an overridden `tolist` isn't asked.)
        t = Twice("i", [1, 2, 3])
        for _ in range(N // 10):
            got = (4 in t, 3 in t, t.count(2), t.index(3), t == Twice("i", [1, 2, 3]))
        self.assertEqual(got, (False, True, 1, 2, True))
        self.assertEqual(t.tolist(), [2, 4, 6])
        self.assertEqual(t.pop(), 3)
        t.insert(0, 9)
        t.remove(2)
        t.extend(Twice("i", [5]))
        t.reverse()
        del t[0]
        self.assertEqual(t.tolist(), [2, 18])
        self.assertIs(type(t), Twice)


class EqualityAndBytes(unittest.TestCase):
    def test_equal(self):
        a, b = array.array("i", [1, 2, 3]), array.array("i", [1, 2, 3])
        c, d = array.array("i", [1, 2]), array.array("i", [1, 2, 4])
        for _ in range(N):
            got = (a == b, a != b, a == c, a != c, a == d, a == a, a != a)
        self.assertEqual(got, (True, False, False, True, False, True, False))
        self.assertEqual(array.array("i"), array.array("i"))

    def test_floats_compare_by_value(self):
        nan = float("nan")
        a = array.array("d", [1.0, nan])
        z, nz = array.array("d", [0.0]), array.array("d", [-0.0])
        for _ in range(N):
            got = (a == a, a != a, z == nz, z != nz)
        self.assertEqual(got, (False, True, True, False))
        f = array.array("f", [0.5, 1.5])
        self.assertEqual(f, array.array("f", [0.5, 1.5]))
        self.assertNotEqual(f, array.array("f", [0.5, 2.5]))

    def test_other_typecodes_and_types(self):
        i, d = array.array("i", [1, 2]), array.array("d", [1.0, 2.0])
        for _ in range(N // 10):
            got = (i == d, i != d, i == [1, 2], i != [1, 2], i == array.array("q", [1, 2]))
        self.assertEqual(got, (True, False, False, True, True))
        self.assertEqual(array.array("w", "ab"), array.array("w", "ab"))
        self.assertFalse(i == None)  # noqa: E711

    def test_tobytes(self):
        a = array.array("i", [1, 2, 3])
        for _ in range(N):
            b = a.tobytes()
        self.assertIs(type(b), bytes)
        self.assertEqual(len(b), 3 * a.itemsize)
        c = array.array("i")
        c.frombytes(b)
        self.assertEqual(c, a)
        self.assertEqual(array.array("d").tobytes(), b"")
        self.assertEqual(array.array("w", "a").tobytes(), "a".encode("utf-32-le" if __import__("sys").byteorder == "little" else "utf-32-be"))
        a.append(4)
        self.assertEqual(len(b), 3 * a.itemsize)


class TupleConstruction(unittest.TestCase):
    def test_tuple_and_list_sources(self):
        for _ in range(N):
            a = array.array("i", (1, 2, 3))
            b = array.array("d", (1.5, 2.5))
            c = array.array("i", ())
            d = array.array("d", (1, 2))
        self.assertEqual((a.tolist(), b.tolist(), c.tolist(), d.tolist()), ([1, 2, 3], [1.5, 2.5], [], [1.0, 2.0]))
        self.assertEqual(a, array.array("i", [1, 2, 3]))
        for bad in ((1, "x"), (1.5,), (2**40,)):
            with self.assertRaises((TypeError, OverflowError)):
                array.array("i", bad)


class Point:
    __slots__ = ("x", "y", "z")

    def __init__(self, x, y, z):
        self.x, self.y, self.z = x, y, z


class Record:
    kind = "record"

    def __init__(self, a, b):
        self.a, self.b = a, b

    @property
    def total(self):
        return self.a + self.b


class Getters(unittest.TestCase):
    def test_two_and_three_names(self):
        g2, g3 = operator.attrgetter("x", "y"), operator.attrgetter("z", "x", "y")
        p = Point(1, 2, 3)
        for _ in range(N):
            a, b = g2(p), g3(p)
        self.assertEqual((a, b), ((1, 2), (3, 1, 2)))
        self.assertIs(type(a), tuple)

    def test_mixed_sources(self):
        g = operator.attrgetter("a", "kind", "total", "b")
        r = Record(1, 2)
        for _ in range(N):
            got = g(r)
        self.assertEqual(got, (1, "record", 3, 2))
        r.kind = "own"
        self.assertEqual(g(r), (1, "own", 3, 2))

    def test_missing_and_dotted(self):
        g = operator.attrgetter("x", "missing")
        p = Point(1, 2, 3)
        for _ in range(5):
            with self.assertRaises(AttributeError):
                g(p)
        r = Record(Point(1, 2, 3), 0)
        d = operator.attrgetter("a.x", "b", "a.z")
        for _ in range(N):
            got = d(r)
        self.assertEqual(got, (1, 0, 3))

    def test_values_follow_updates(self):
        g = operator.attrgetter("x", "y")
        p = Point(0, 0, 0)
        for i in range(N):
            p.x = i
            p.y = [i]
            self.assertEqual(g(p), (i, [i]))

    def test_as_sort_key(self):
        pts = [Point(i % 3, -i, 0) for i in range(30)]
        for _ in range(20):
            got = sorted(pts, key=operator.attrgetter("x", "y"))
        self.assertEqual([(p.x, p.y) for p in got], sorted((p.x, p.y) for p in pts))


if __name__ == "__main__":
    unittest.main()
