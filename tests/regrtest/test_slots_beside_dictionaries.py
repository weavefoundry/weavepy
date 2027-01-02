"""Attributes by name of objects that have both slots and a dictionary."""

import unittest

N = 400


class Both:
    __slots__ = ("x", "y", "__dict__", "__weakref__")
    kind = "both"

    def __init__(self, x):
        self.x = x
        self.other = x + 1


class Hooked(Both):
    def __getattr__(self, name):
        return name + "?"


def look(o, n):
    out = None
    for _ in range(n):
        out = (hasattr(o, "x"), getattr(o, "x", "none"),
               hasattr(o, "y"), getattr(o, "y", "none"),
               hasattr(o, "other"), getattr(o, "other", "none"),
               getattr(o, "kind", "none"))
    return out


def store(o, n):
    for i in range(n):
        setattr(o, "x", i)
        setattr(o, "other", [i])
    return o.x, o.other


class SlotsBesideDictionaries(unittest.TestCase):
    def test_reads(self):
        for published in False, True:
            o = Both(5)
            if published:
                o.__dict__
            self.assertEqual(look(o, N),
                             (True, 5, False, "none", True, 6, "both"))
            o.y = None
            self.assertEqual(look(o, N),
                             (True, 5, True, None, True, 6, "both"))
            del o.x, o.other
            self.assertEqual(look(o, N),
                             (False, "none", True, None, False, "none",
                              "both"))

    def test_slot_comes_before_the_dictionary(self):
        o = Both(5)
        o.__dict__.update(x="hidden", y="hidden", kind="own")
        self.assertEqual(look(o, N),
                         (True, 5, False, "none", True, 6, "own"))
        self.assertEqual(o.__dict__["x"], "hidden")
        o.x = 7
        self.assertEqual(look(o, 1)[:2], (True, 7))
        with self.assertRaises(AttributeError):
            o.y

    def test_stores(self):
        for published in False, True:
            o = Both(5)
            if published:
                o.__dict__["x"] = "hidden"
            self.assertEqual(store(o, N), (N - 1, [N - 1]))
            self.assertEqual(o.__dict__["other"], [N - 1])
            self.assertEqual(o.__dict__.get("x"),
                             "hidden" if published else None)

    def test_store_lets_go_of_the_old_value(self):
        gone = []

        class Told:
            def __init__(self, i):
                self.i = i

            def __del__(self):
                gone.append(self.i)

        o = Both(0)
        o.__dict__
        for i in range(N):
            setattr(o, "x", Told(i))
            self.assertEqual(gone, list(range(i)))
        o.x = None
        self.assertEqual(len(gone), N)

    def test_hook_answers_for_an_unset_slot(self):
        o = Hooked(5)
        o.__dict__
        self.assertEqual(look(o, N),
                         (True, 5, True, "y?", True, 6, "both"))

    def test_mixed(self):
        plain, published, hidden = Both(1), Both(2), Both(3)
        published.__dict__
        hidden.__dict__["x"] = "hidden"
        objects = [plain, published, hidden]
        total = 0
        for i in range(N):
            for o in objects:
                total += getattr(o, "x") + (not hasattr(o, "y"))
        self.assertEqual(total, N * 9)


if __name__ == "__main__":
    unittest.main()
