"""copy.deepcopy of XML trees with many elements inside each other."""
import copy
import unittest
import xml.etree.ElementTree as ET


def chain(depth, cls=ET.Element):
    root = top = cls("e0", {"n": "0"})
    for i in range(1, depth):
        child = cls("e%d" % i, {"n": str(i)})
        child.text = "t%d" % i
        top.append(child)
        top = child
    return root


def spine(root):
    found = []
    while True:
        found.append(root)
        if not len(root):
            return found
        root = root[0]


class DeepTrees(unittest.TestCase):
    def check(self, depth):
        root = chain(depth)
        made = copy.deepcopy(root)
        one, other = spine(root), spine(made)
        self.assertEqual(len(one), len(other))
        for a, b in zip(one, other):
            self.assertIsNot(a, b)
            self.assertIsNot(a.attrib, b.attrib)
            self.assertEqual((a.tag, a.text, a.tail, a.attrib),
                             (b.tag, b.text, b.tail, b.attrib))

    def test_depths(self):
        for depth in (1, 2, 15, 16, 17, 66, 67, 68, 200, 1000, 3000):
            self.check(depth)

    def test_what_is_shared(self):
        shared = ET.Element("shared")
        root = chain(100)
        spine(root)[-1].append(shared)
        root.append(shared)
        made = copy.deepcopy(root)
        self.assertEqual(made[1].tag, "shared")
        self.assertIsNot(made[1], shared)

    def test_values_in_elements(self):
        # Containers in an element, and elements in containers.
        root = chain(5)
        root.set("k", [1, {"deep": [2]}])
        made = copy.deepcopy([root, {"r": root}])
        self.assertEqual(made[0].get("k"), [1, {"deep": [2]}])
        self.assertIsNot(made[0].get("k"), root.get("k"))

    def test_deep_lists_are_refused(self):
        value = []
        for _ in range(100_000):
            value = [value]
        self.assertRaises(RecursionError, copy.deepcopy, value)
        while value:
            value = value.pop()

    def test_subclasses(self):
        class Mine(ET.Element):
            pass
        root = chain(20, Mine)
        made = copy.deepcopy(root)
        self.assertEqual([e.tag for e in spine(made)],
                         [e.tag for e in spine(root)])


if __name__ == "__main__":
    unittest.main()
