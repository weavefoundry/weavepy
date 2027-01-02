"""An OrderedDict's contents taken whole, by each thing that takes an
iterable, in the order its own moves and stores leave."""

import unittest
from collections import OrderedDict

ROUNDS = 200


class Sub(OrderedDict):
    pass


class Told(OrderedDict):
    """One whose iteration is its own."""

    def __iter__(self):
        return iter(["own"])

    def values(self):
        return ["own value"]


def every(d, keys):
    values = [d[k] for k in keys]
    items = [(k, d[k]) for k in keys]
    for view, want in (
        (d, keys),
        (d.keys(), keys),
        (d.values(), values),
        (d.items(), items),
    ):
        yield list(view), want
        yield list(tuple(view)), want
        yield [*view], want
        yield list((*view,)), want
        yield [x for x in view], want
        yield list(map(lambda x: x, view)), want
        yield list(enumerate(view)), list(enumerate(want))
        out = [0]
        out.extend(view)
        yield out, [0] + want
        yield set(view), set(want)
        yield frozenset(view), set(want)
        yield sorted(view), sorted(want)
        yield len(view), len(want)
        yield list(reversed(view)), want[::-1]
    yield sum(d.values()), sum(values)
    yield dict(d.items()), dict(items)
    yield list(dict(d)), keys
    yield list(d.copy()), keys


class Contents(unittest.TestCase):
    def check(self, d, keys):
        for got, want in every(d, keys):
            self.assertEqual(got, want)

    def test_moves_and_stores(self):
        for cls in (OrderedDict, Sub):
            for _ in range(ROUNDS):
                d = cls([("a", 1), ("b", 2), ("c", 3)])
                self.check(d, ["a", "b", "c"])
                d.move_to_end("a")
                self.check(d, ["b", "c", "a"])
                d.move_to_end("c", last=False)
                self.check(d, ["c", "b", "a"])
                d["b"] = 9
                self.check(d, ["c", "b", "a"])
                del d["b"]
                d["b"] = 7
                self.check(d, ["c", "a", "b"])
                self.assertEqual(d.popitem(last=False), ("c", 3))
                self.check(d, ["a", "b"])
                d.clear()
                self.check(d, [])

    def test_overrides_heard(self):
        d = Told(a=1, b=2)
        for _ in range(ROUNDS):
            self.assertEqual(list(d), ["own"])
            self.assertEqual([*d], ["own"])
            self.assertEqual(list(d.values()), ["own value"])
            self.assertEqual(list(OrderedDict.values(d)), [1, 2])

    def test_changed_while_read(self):
        for _ in range(ROUNDS):
            d = OrderedDict.fromkeys(range(5))
            with self.assertRaises(RuntimeError):
                for k in d.keys():
                    d[k + 100] = 1

    def test_items_apart(self):
        d = OrderedDict(a=[1], b=[2])
        for _ in range(ROUNDS):
            pairs = list(d.items())
            self.assertIsNot(pairs[0], list(d.items())[0])
            self.assertIs(pairs[0][1], d["a"])


if __name__ == "__main__":
    unittest.main()
