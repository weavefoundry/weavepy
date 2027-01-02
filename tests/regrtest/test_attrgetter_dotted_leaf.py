"""`operator.attrgetter` with dotted names, whose leaf half reads each step
in turn: plain fields, a property or `__getattr__` midway (the full path),
a missing step's `AttributeError`, several names, and hot loops."""

import operator
import unittest


class Node:
    def __init__(self, v, nxt=None):
        self.v = v
        self.nxt = nxt


class WithProp:
    def __init__(self, inner):
        self._inner = inner

    @property
    def inner(self):
        return self._inner


class Hook:
    def __getattr__(self, name):
        return Node(name)


class DottedAttrgetter(unittest.TestCase):
    def test_plain_chain(self):
        g = operator.attrgetter("nxt.nxt.v")
        n = Node(1, Node(2, Node(3)))
        for _ in range(400):
            self.assertEqual(g(n), 3)

    def test_several_names(self):
        g = operator.attrgetter("v", "nxt.v")
        n = Node(1, Node(2))
        for _ in range(400):
            self.assertEqual(g(n), (1, 2))

    def test_property_and_hook_midway(self):
        g = operator.attrgetter("inner.v")
        h = operator.attrgetter("anything.v")
        for i in range(300):
            self.assertEqual(g(WithProp(Node(i))), i)
            self.assertEqual(h(Hook()), "anything")

    def test_missing_step(self):
        g = operator.attrgetter("nxt.v")
        with self.assertRaises(AttributeError) as cm:
            g(Node(1))
        self.assertIn("'NoneType' object has no attribute 'v'", str(cm.exception))
        with self.assertRaises(AttributeError):
            operator.attrgetter("nope.v")(Node(1))

    def test_builtin_values(self):
        g = operator.attrgetter("real.bit_length")
        for i in range(300):
            self.assertEqual(g(i)(), i.bit_length())
        self.assertEqual(operator.attrgetter("__class__.__name__")(1.5), "float")

    def test_sort_key(self):
        items = [Node(0, Node(k)) for k in (3, 1, 2)]
        out = sorted(items, key=operator.attrgetter("nxt.v"))
        self.assertEqual([x.nxt.v for x in out], [1, 2, 3])


if __name__ == "__main__":
    unittest.main()
