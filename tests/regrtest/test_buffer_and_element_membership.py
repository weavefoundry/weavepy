"""`in`, set() and tuple() over memoryviews, byte strings and
`xml.etree` elements, in loops long enough to compile."""

import array
import unittest
import xml.etree.ElementTree as ET

N = 300


class MemoryViewMembership(unittest.TestCase):
    def test_ints_and_bools(self):
        mv = memoryview(bytes(range(0, 200, 3)))
        hits = 0
        for _ in range(N):
            hits += (3 in mv) + (4 in mv) + (True in memoryview(b"\x01"))
            hits += (False in memoryview(b"\x02")) + (300 in mv) + (-3 in mv)
        self.assertEqual(hits, 2 * N)

    def test_floats_and_others(self):
        mv = memoryview(b"\x00\x05\x09")
        for _ in range(N):
            self.assertIn(5.0, mv)
            self.assertNotIn(5.5, mv)
            self.assertNotIn("5", mv)
            self.assertIn(9 + 0j, mv)

    def test_other_formats(self):
        a = array.array("i", [1, -2, 300])
        mv = memoryview(a)
        cast = memoryview(b"\x01\x00\x02\x00").cast("H")
        for _ in range(N):
            self.assertIn(-2, mv)
            self.assertIn(300, mv)
            self.assertNotIn(4, mv)
            self.assertIn(2, cast)
            self.assertNotIn(0, cast)

    def test_released(self):
        mv = memoryview(b"abc")
        mv.release()
        for _ in range(3):
            with self.assertRaises(ValueError):
                97 in mv
            with self.assertRaises(ValueError):
                tuple(mv)
            with self.assertRaises(ValueError):
                set(mv)

    def test_tuple_and_set(self):
        data = bytes([5, 1, 5, 200, 0])
        mv = memoryview(data)
        for _ in range(N):
            self.assertEqual(tuple(mv), (5, 1, 5, 200, 0))
            self.assertEqual(set(mv), {0, 1, 5, 200})
            self.assertEqual(list(mv[1:4]), [1, 5, 200])
        self.assertEqual(tuple(memoryview(b"")), ())


class ByteSets(unittest.TestCase):
    def test_kinds(self):
        for _ in range(N):
            self.assertEqual(set(b"hello"), {104, 101, 108, 111})
            self.assertEqual(set(bytearray(b"\xff\x00\xff")), {0, 255})
            self.assertEqual(frozenset(b"aa"), frozenset({97}))
            self.assertEqual(set(b""), set())

    def test_order_matches_ints(self):
        data = bytes([250, 3, 129, 3, 7, 64])
        expected = set()
        for b in data:
            expected.add(b)
        for _ in range(N):
            got = set(data)
            self.assertEqual(got, expected)
            self.assertEqual(list(got), list(expected))

    def test_set_is_mutable(self):
        s = set(b"ab")
        s.add(1)
        self.assertEqual(s, {97, 98, 1})


class Eq:
    def __init__(self, target):
        self.target = target

    def __eq__(self, other):
        return other is self.target


class ElementMembership(unittest.TestCase):
    def setUp(self):
        self.root = ET.fromstring("<r><a/><b/><c/></r>")

    def test_children(self):
        kids = list(self.root)
        other = ET.Element("a")
        for _ in range(N):
            self.assertIn(kids[1], self.root)
            self.assertNotIn(other, self.root)
            self.assertNotIn("a", self.root)
            self.assertNotIn(None, self.root)

    def test_needle_with_eq(self):
        kids = list(self.root)
        for _ in range(N):
            self.assertIn(Eq(kids[2]), self.root)
            self.assertNotIn(Eq(None), self.root)

    def test_child_with_eq(self):
        class Child(ET.Element):
            def __eq__(self, other):
                return other == "x"

            __hash__ = ET.Element.__hash__

        root = ET.Element("r")
        root.append(ET.Element("a"))
        root.append(Child("b"))
        for _ in range(N):
            self.assertIn("x", root)
            self.assertNotIn("y", root)

    def test_mutation_between(self):
        root = ET.Element("r")
        child = ET.SubElement(root, "a")
        for i in range(N):
            self.assertEqual(child in root, i % 2 == 0)
            if i % 2 == 0:
                root.remove(child)
            else:
                root.append(child)


if __name__ == "__main__":
    unittest.main()
