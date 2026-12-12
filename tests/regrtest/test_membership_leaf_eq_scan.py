"""`x in seq` of an instance whose `__eq__` is a short pure method.

A list or tuple scan resolves the item's `__eq__` once and calls it on
each member of the item's own class. Members of other classes, answers
that aren't bools, methods with effects, and lists that change while
scanned must all keep CPython's results.
"""

import unittest


class Pt:
    __slots__ = ("x", "y")

    def __init__(self, x, y):
        self.x = x
        self.y = y

    def __eq__(self, o):
        if not isinstance(o, Pt):
            return NotImplemented
        return (self.x, self.y) == (o.x, o.y)

    __hash__ = None


class SubPt(Pt):
    __slots__ = ()


class Odd:
    def __init__(self, v):
        self.v = v

    def __eq__(self, o):
        return self.v if isinstance(o, Odd) else NotImplemented


class Logged:
    log = []

    def __init__(self, v):
        self.v = v

    def __eq__(self, o):
        Logged.log.append(self.v)
        return isinstance(o, Logged) and self.v == o.v


class Shrinker:
    def __init__(self, v, seq):
        self.v = v
        self.seq = seq

    def __eq__(self, o):
        if self.seq:
            self.seq.pop()
        return False


class MembershipTests(unittest.TestCase):
    def test_hits_and_misses(self):
        pts = [Pt(i % 5, i % 3) for i in range(12)]
        tup = tuple(pts)
        for _ in range(300):
            self.assertIn(Pt(2, 2), pts)
            self.assertNotIn(Pt(9, 9), pts)
            self.assertIn(pts[7], tup)
            self.assertIn(Pt(4, 1), tup)
            self.assertNotIn(Pt(1, 9), tup)
            self.assertEqual(pts.count(Pt(0, 0)), 1)
            self.assertEqual(pts.index(Pt(1, 1)), 1)

    def test_other_classes_and_values(self):
        pts = [1, "a", None, SubPt(1, 1), Pt(2, 2)]
        for _ in range(300):
            self.assertIn(Pt(1, 1), pts)
            self.assertIn(Pt(2, 2), pts)
            self.assertNotIn(Pt(3, 3), pts)
            self.assertIn(SubPt(2, 2), pts)

    def test_non_bool_answers(self):
        items = [Odd(0), Odd(""), Odd([1])]
        for _ in range(300):
            self.assertIn(Odd(None), items)
            self.assertNotIn(Odd(None), items[:2])

    def test_member_methods_run_in_order(self):
        items = [Logged(i) for i in range(5)]
        for _ in range(100):
            Logged.log.clear()
            self.assertIn(Logged(3), items)
            self.assertEqual(Logged.log, [0, 1, 2, 3])

    def test_list_shrinking_during_scan(self):
        seq = [1, 2, 3, 4, 5, 6]
        probe = Shrinker(0, seq)
        self.assertNotIn(probe, seq)
        self.assertLess(len(seq), 6)


if __name__ == "__main__":
    unittest.main()
