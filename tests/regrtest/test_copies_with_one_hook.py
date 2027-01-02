"""A class's __copy__ is for copy(), its __deepcopy__ for deepcopy()."""
import copy
import unittest
import xml.etree.ElementTree as ET


class Shallow:
    def __init__(self):
        self.items = [1]

    def __copy__(self):
        return "shallow"


class Deep:
    def __init__(self):
        self.items = [1]

    def __deepcopy__(self, memo):
        return "deep"


class Both(Shallow, Deep):
    pass


class Slots:
    __slots__ = ("a", "b")

    def __copy__(self):
        return "slots"


class OneHook(unittest.TestCase):
    def test_each(self):
        for _ in range(100):
            s, d, b = Shallow(), Deep(), Both()
            self.assertEqual(copy.copy(s), "shallow")
            made = copy.deepcopy(s)
            self.assertIs(type(made), Shallow)
            self.assertEqual(made.items, [1])
            self.assertIsNot(made.items, s.items)
            self.assertEqual(copy.deepcopy(d), "deep")
            made = copy.copy(d)
            self.assertIs(type(made), Deep)
            self.assertIs(made.items, d.items)
            self.assertEqual(copy.copy(b), "shallow")
            self.assertEqual(copy.deepcopy(b), "deep")

    def test_nested(self):
        value = [Shallow(), Deep(), {"k": Shallow()}]
        made = copy.deepcopy(value)
        self.assertIs(type(made[0]), Shallow)
        self.assertEqual(made[1], "deep")
        self.assertIs(type(made[2]["k"]), Shallow)
        self.assertIsNot(made[2]["k"], value[2]["k"])

    def test_slots(self):
        s = Slots()
        s.a = [1]
        self.assertEqual(copy.copy(s), "slots")
        made = copy.deepcopy(s)
        self.assertEqual(made.a, [1])
        self.assertIsNot(made.a, s.a)
        self.assertFalse(hasattr(made, "b"))

    def test_hooks_given_later(self):
        class Late:
            pass
        x = Late()
        self.assertIs(type(copy.copy(x)), Late)
        Late.__copy__ = lambda self: "late"
        self.assertEqual(copy.copy(x), "late")
        self.assertIs(type(copy.deepcopy(x)), Late)
        Late.__deepcopy__ = lambda self, memo: "later"
        self.assertEqual(copy.deepcopy(x), "later")

    def test_elements(self):
        root = ET.fromstring("<a x='1'><b>t</b><c/>u</a>")
        made = copy.deepcopy(root)
        self.assertEqual(ET.tostring(made), ET.tostring(root))
        self.assertIsNot(made[0], root[0])
        made[0].text = "z"
        self.assertEqual(root[0].text, "t")
        made = copy.copy(root)
        self.assertIs(made[0], root[0])


if __name__ == "__main__":
    unittest.main()
