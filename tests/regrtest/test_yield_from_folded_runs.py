"""Draining consumers of a generator resting in `yield from` a cursor.

`sum`, `any`, `all`, `list` and `set.update` over a generator that
delegates to a list's, tuple's or range's cursor take runs of its items
straight into their result; long runs, values the consumer can't fold,
code after the delegation, and the cursor's own state must all stay as
item-by-item resumes leave them.
"""

import unittest


def frm(xs, after=None):
    yield from xs
    if after is not None:
        yield after


def chained(*parts):
    for p in parts:
        yield from p


class FoldedRunTests(unittest.TestCase):
    def test_sum(self):
        for _ in range(200):
            self.assertEqual(sum(frm(range(10))), 45)
            self.assertEqual(sum(frm([1, 2, 3], 4)), 10)
            self.assertEqual(sum(frm((1.5, 2.5))), 4.0)
            self.assertEqual(sum(chained(range(3), [10], (100,))), 113)
        self.assertEqual(sum(frm(range(10_000))), 49_995_000)
        self.assertEqual(sum(frm([2**62, 2**62, 2**62])), 3 * 2**62)
        self.assertEqual(sum(frm([1, 2.5, 3])), 6.5)
        self.assertEqual(sum(frm([[1], [2]]), []), [1, 2])
        with self.assertRaises(TypeError):
            sum(frm([1, "a", 2]))

    def test_truth_and_collect(self):
        self.assertTrue(any(frm([0, 0, 3, 0])))
        self.assertFalse(any(frm(range(0))))
        self.assertFalse(all(frm(range(1000))))
        self.assertTrue(all(frm(range(1, 1000))))
        self.assertEqual(list(frm(range(600), "end"))[-2:], [599, "end"])
        s = {"x"}
        s.update(frm(["a", "b", "a"]))
        self.assertEqual(s, {"x", "a", "b"})

    def test_partial_consumption(self):
        it = iter(range(1000))
        g = frm(it)
        self.assertTrue(any(x > 300 for x in g))
        self.assertEqual(next(it), 302)
        g = frm(range(1000))
        self.assertTrue(any(g))
        self.assertEqual(next(g), 2)
        self.assertEqual(sum(g), sum(range(3, 1000)))
        with self.assertRaises(StopIteration):
            next(g)

    def test_delegate_and_after(self):
        log = []

        def gen():
            log.append("start")
            yield from [1, 2, 3]
            log.append("middle")
            yield from range(400)
            log.append("end")
            return "done"

        self.assertEqual(sum(gen()), 6 + sum(range(400)))
        self.assertEqual(log, ["start", "middle", "end"])
        g = gen()
        next(g)
        self.assertIsNotNone(g.gi_yieldfrom)
        self.assertEqual(sum(g), 5 + sum(range(400)))
        self.assertIsNone(g.gi_frame)

    def test_delegate_resumed_from_a_drained_generator(self):
        # (ElementPath's selector chain: `list()` drains the outer
        # generator, whose loop resumes the inner one, resting in `yield
        # from` a list; the inner one's items are the outer one's input.)
        class Node:
            def __init__(self, tag, kids=()):
                self.tag = tag
                self.kids = list(kids)

            def iter(self, tag):
                if self.tag == tag:
                    yield self
                for k in self.kids:
                    yield from k.iter(tag)

        def select_self(result):
            yield from result

        def select_descendants(result):
            for elem in result:
                for e in elem.iter("tag"):
                    if e is not elem:
                        yield e

        root = Node("body", [Node("tag"), Node("tag"), Node("s", [Node("tag")])])
        for _ in range(300):
            got = list(select_descendants(select_self([root])))
            self.assertEqual([e.tag for e in got], ["tag"] * 3)
            self.assertEqual(sum(1 for _ in select_descendants(select_self([root]))), 3)

    def test_list_changed_meanwhile(self):
        xs = list(range(5))

        def gen():
            yield from xs

        g = gen()
        self.assertEqual(next(g), 0)
        xs.append(99)
        self.assertEqual(sum(g), 1 + 2 + 3 + 4 + 99)


if __name__ == "__main__":
    unittest.main()
