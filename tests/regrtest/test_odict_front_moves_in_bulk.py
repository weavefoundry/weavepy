"""Many `OrderedDict.move_to_end(k, last=False)` calls on one large dict,
mixed with appends, removals from either end, reads by position and
copies: the order always matches a list kept alongside, and a dict's
copies, iterators, equality and reversal see the same keys."""

import collections
import random
import unittest


class FrontMovesInBulk(unittest.TestCase):
    def check(self, od, model):
        self.assertEqual(list(od), model)
        self.assertEqual(len(od), len(model))
        self.assertEqual(list(reversed(od)), model[::-1])
        self.assertEqual(list(od.items())[:3], [(k, k * 10) for k in model[:3]])
        if model:
            self.assertEqual(next(iter(od)), model[0])
            self.assertEqual(next(reversed(od)), model[-1])

    def test_repeated_front_moves(self):
        n = 500
        od = collections.OrderedDict((k, k * 10) for k in range(n))
        model = list(range(n))
        for i in range(3000):
            k = (i * 37) % n
            od.move_to_end(k, last=False)
            model.remove(k)
            model.insert(0, k)
            if i % 250 == 0:
                self.check(od, model)
        self.check(od, model)
        for k in model:
            self.assertEqual(od[k], k * 10)

    def test_front_moves_with_edits(self):
        rng = random.Random(1234)
        od = collections.OrderedDict()
        model = []
        fresh = 0
        for step in range(6000):
            op = rng.randrange(10)
            if op < 3 or len(model) < 40:
                od[fresh] = fresh * 10
                model.append(fresh)
                fresh += 1
            elif op < 6:
                k = model[rng.randrange(len(model))]
                od.move_to_end(k, last=False)
                model.remove(k)
                model.insert(0, k)
            elif op == 6:
                k = model[rng.randrange(len(model))]
                od.move_to_end(k)
                model.remove(k)
                model.append(k)
            elif op == 7:
                self.assertEqual(od.popitem(last=False), (model[0], model[0] * 10))
                model.pop(0)
            elif op == 8:
                self.assertEqual(od.popitem(), (model[-1], model[-1] * 10))
                model.pop()
            else:
                k = model[rng.randrange(len(model))]
                del od[k]
                model.remove(k)
            if step % 500 == 0:
                self.check(od, model)
        self.check(od, model)

    def test_copies_and_equality_after_front_moves(self):
        od = collections.OrderedDict((k, k * 10) for k in range(100))
        for k in range(99, 49, -1):
            od.move_to_end(k, last=False)
        expected = list(range(50, 100)) + list(range(50))
        self.check(od, expected)
        cp = od.copy()
        self.check(cp, expected)
        self.assertEqual(cp, od)
        self.assertEqual(dict(od), {k: k * 10 for k in range(100)})
        self.assertEqual(collections.OrderedDict(od), od)
        cp.move_to_end(0, last=False)
        self.assertNotEqual(cp, od)

    def test_mutation_during_iteration(self):
        od = collections.OrderedDict((k, k) for k in range(200))
        for k in range(150, 200):
            od.move_to_end(k, last=False)
        with self.assertRaises(RuntimeError):
            for k in od:
                od.move_to_end(199 - k % 50, last=False)

    def test_plain_dict_order_kept(self):
        d = {k: k for k in range(300)}
        od = collections.OrderedDict(d)
        for k in range(299, 199, -1):
            od.move_to_end(k, last=False)
        self.assertEqual(list(d), list(range(300)))
        self.assertEqual(list(od)[:3], [200, 201, 202])
        self.assertEqual(list(od)[100:103], [0, 1, 2])


if __name__ == "__main__":
    unittest.main()
