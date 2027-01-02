"""`OrderedDict.move_to_end` to either end, from every position.

A move to the front renumbers every entry it passes, in one pass over the
table when the run is a good share of it. The order, the lookups, and the
order after later inserts and removals must match a list kept alongside,
for dicts small enough to have no table and large ones.
"""

import collections
import random
import unittest


class MoveToEndOrder(unittest.TestCase):
    def check(self, od, model):
        self.assertEqual(list(od), model)
        for i, k in enumerate(model):
            self.assertEqual(od[k], k * 10)
            self.assertIn(k, od)
        self.assertNotIn(-1, od)

    def test_every_position(self):
        for n in (2, 5, 8, 9, 16, 40, 200):
            for last in (False, True):
                for at in range(n):
                    od = collections.OrderedDict((k, k * 10) for k in range(n))
                    model = list(range(n))
                    k = model[at]
                    od.move_to_end(k, last=last)
                    model.remove(k)
                    if last:
                        model.append(k)
                    else:
                        model.insert(0, k)
                    self.check(od, model)

    def test_back_and_forth(self):
        words = "The quick brown fox jumps over the lazy dog".split()
        od = collections.OrderedDict((w, i) for i, w in enumerate(words))
        before = list(od.items())
        for _ in range(3000):
            od.move_to_end("fox")
            od.move_to_end("fox", last=False)
        self.assertEqual(list(od)[0], "fox")
        rest = [kv for kv in before if kv[0] != "fox"]
        self.assertEqual(list(od.items())[1:], rest)
        self.assertEqual(od["fox"], 3)

    def test_random_moves_with_edits(self):
        rng = random.Random(7)
        for n in (12, 64, 300):
            od = collections.OrderedDict((k, k * 10) for k in range(n))
            model = list(range(n))
            nxt = n
            for step in range(2000):
                op = rng.random()
                if op < 0.6 and model:
                    k = rng.choice(model)
                    last = rng.random() < 0.5
                    od.move_to_end(k, last=last)
                    model.remove(k)
                    model.append(k) if last else model.insert(0, k)
                elif op < 0.8 and model:
                    k = rng.choice(model)
                    del od[k]
                    model.remove(k)
                else:
                    od[nxt] = nxt * 10
                    model.append(nxt)
                    nxt += 1
                if step % 97 == 0:
                    self.check(od, model)
            self.check(od, model)
            self.assertEqual(list(reversed(od)), model[::-1])
            if model:
                k, v = od.popitem(last=False)
                self.assertEqual((k, v), (model[0], model[0] * 10))

    def test_missing_key(self):
        od = collections.OrderedDict.fromkeys("abcde")
        for _ in range(200):
            with self.assertRaises(KeyError):
                od.move_to_end("z", last=False)
        self.assertEqual("".join(od), "abcde")


if __name__ == "__main__":
    unittest.main()
