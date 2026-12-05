"""Instance attributes found by name hash: getattr, setattr and attribute
reads over instances with many attributes, with names built at run time
(not interned) as well as literal ones, and names that collide with a
method on the class."""

import unittest


def make_class(n):
    names = ["a%d" % i for i in range(n)]

    class Many:
        def __init__(self):
            for i, name in enumerate(names):
                setattr(self, name, i)

        def method(self):
            return "method"

        def get(self, k):
            return getattr(self, k)

    return Many, names


class SplitAttrHashedLookups(unittest.TestCase):
    def test_getattr_hits_and_misses(self):
        Many, names = make_class(30)
        for _ in range(300):
            m = Many()
            for i, name in enumerate(names):
                # A fresh, non-interned string with the same text.
                built = "".join(["a", str(i)])
                self.assertEqual(getattr(m, built), i)
                self.assertEqual(getattr(m, name), i)
            self.assertEqual(getattr(m, "missing", "dflt"), "dflt")
            self.assertEqual(getattr(m, "".join(["miss", "ing"]), 7), 7)
            self.assertFalse(hasattr(m, "a30"))
            self.assertTrue(hasattr(m, "a29"))
            self.assertEqual(getattr(m, "method")(), "method")

    def test_instance_value_shadows_method(self):
        Many, names = make_class(20)
        for _ in range(300):
            m = Many()
            self.assertEqual(m.method(), "method")
            m.method = lambda: "own"
            self.assertEqual(m.method(), "own")
            self.assertEqual(getattr(m, "".join(["met", "hod"]))(), "own")
            del m.method
            self.assertEqual(m.method(), "method")

    def test_setattr_replaces_in_place(self):
        Many, names = make_class(25)
        for _ in range(300):
            m = Many()
            for i in range(25):
                setattr(m, "".join(["a", str(i)]), i * 2)
            self.assertEqual([getattr(m, n) for n in names], [i * 2 for i in range(25)])
            setattr(m, "".join(["extra", "_x"]), 5)
            self.assertEqual(m.extra_x, 5)
            self.assertEqual(list(vars(m))[-1], "extra_x")
            self.assertEqual(len(vars(m)), 26)

    def test_attribute_reads_after_class_change(self):
        Many, names = make_class(18)
        out = []
        for j in range(400):
            m = Many()
            if j == 200:
                Many.extra = "cls"
            out.append((m.a3, getattr(m, "extra", None)))
        self.assertEqual(out[0], (3, None))
        self.assertEqual(out[199], (3, None))
        self.assertEqual(out[200], (3, "cls"))
        self.assertEqual(out[-1], (3, "cls"))


if __name__ == "__main__":
    unittest.main()
