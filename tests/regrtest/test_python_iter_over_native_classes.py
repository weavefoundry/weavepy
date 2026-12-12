"""`for x in obj` in compiled code where `obj`'s class defines `__iter__` in
Python, over classes whose own iteration is native (a deque, an
`OrderedDict` and its views, an array, an `xml.etree` element), and over
plain classes with and without an `__iter__`."""

import array
import collections
import unittest
import xml.etree.ElementTree as ET


def walk(obj):
    out = []
    for x in obj:
        out.append(x)
    return out


class PythonIterOverNativeClasses(unittest.TestCase):
    def test_plain_class(self):
        class Pair:
            def __iter__(self):
                return iter((1, 2))

        class Gen:
            def __iter__(self):
                yield "a"
                yield "b"

        for _ in range(3000):
            self.assertEqual(walk(Pair()), [1, 2])
            self.assertEqual(walk(Gen()), ["a", "b"])

    def test_getitem_only(self):
        class Seq:
            def __getitem__(self, i):
                if i >= 3:
                    raise IndexError(i)
                return i * 10

        for _ in range(2000):
            self.assertEqual(walk(Seq()), [0, 10, 20])

    def test_native_classes_overridden(self):
        class D(collections.deque):
            def __iter__(self):
                yield "deque override"

        class O(collections.OrderedDict):
            def __iter__(self):
                yield "odict override"

        class A(array.array):
            def __iter__(self):
                yield "array override"

        class E(ET.Element):
            def __iter__(self):
                yield "element override"

        d, o, a, e = D([1, 2]), O(k=1), A("i", [1, 2]), E("t")
        e.append(ET.Element("child"))
        for _ in range(2000):
            self.assertEqual(walk(d), ["deque override"])
            self.assertEqual(walk(o), ["odict override"])
            self.assertEqual(walk(a), ["array override"])
            self.assertEqual(walk(e), ["element override"])

    def test_native_classes_kept(self):
        d = collections.deque([1, 2])
        o = collections.OrderedDict(a=1, b=2)
        a = array.array("i", [3, 4])
        e = ET.Element("t")
        e.append(ET.Element("c1"))
        e.append(ET.Element("c2"))
        for _ in range(2000):
            self.assertEqual(walk(d), [1, 2])
            self.assertEqual(walk(o), ["a", "b"])
            self.assertEqual(walk(o.items()), [("a", 1), ("b", 2)])
            self.assertEqual(walk(a), [3, 4])
            self.assertEqual([c.tag for c in walk(e)], ["c1", "c2"])

    def test_iter_assigned_later(self):
        class C:
            def __getitem__(self, i):
                if i >= 2:
                    raise IndexError(i)
                return i

        c = C()
        for _ in range(1000):
            self.assertEqual(walk(c), [0, 1])
        C.__iter__ = lambda self: iter("xy")
        self.assertEqual(walk(c), ["x", "y"])
        del C.__iter__
        self.assertEqual(walk(c), [0, 1])
        d = collections.deque([5])
        collections_deque_iter = collections.deque.__iter__
        self.assertEqual(walk(d), [5])
        self.assertIs(collections.deque.__iter__, collections_deque_iter)


if __name__ == "__main__":
    unittest.main()
