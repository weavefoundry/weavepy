"""Objects with more attributes than fit in one table of shared names: reads,
stores, deletions, and the instance's ``__dict__`` agree with a dictionary
that had the same done to it."""

import copy
import pickle
import random
import unittest

SIZES = (1, 29, 30, 31, 32, 45, 63, 64, 65, 66, 90)


def make_class(size, name="Many"):
    """A class whose ``__init__`` sets ``size`` attributes, with methods
    that read and write some of them."""
    lines = ["class %s:" % name, "    def __init__(self, base):"]
    lines += ["        self.a%d = base + %d" % (i, i) for i in range(size)]
    last = size - 1
    lines += [
        "    def ends(self):",
        "        return self.a0, self.a%d" % last,
        "    def total(self):",
        "        return " + " + ".join("self.a%d" % i for i in range(size)),
        "    def bump(self):",
        "        self.a%d += 1" % last,
        "        self.a0 -= 1",
        "        return self.a%d" % last,
        "    def late(self):",
        "        self.late_one = self.a%d" % last,
        "        return self.late_one",
    ]
    namespace = {"__name__": __name__}
    exec("\n".join(lines), namespace)
    return namespace[name]


class ManyAttributesTest(unittest.TestCase):

    def test_methods_in_a_loop(self):
        for size in SIZES:
            with self.subTest(size):
                cls = make_class(size)
                objects = [cls(k) for k in range(5)]
                total = sum(range(size))
                for turn in range(400):
                    for k, o in enumerate(objects):
                        self.assertEqual(o.total(), size * k + total)
                        if size > 1:
                            self.assertEqual(o.ends(), (k - turn, k + size - 1 + turn))
                            self.assertEqual(o.bump(), k + size + turn)
                for k, o in enumerate(objects):
                    self.assertEqual(o.late(), getattr(o, "a%d" % (size - 1)))
                    self.assertEqual(
                        list(vars(o)),
                        ["a%d" % i for i in range(size)] + ["late_one"])
                    self.assertEqual(o.late(), vars(o)["late_one"])

    def test_against_a_dictionary(self):
        rng = random.Random(178)
        for size in SIZES:
            cls = make_class(size)
            names = ["a%d" % i for i in range(size)] + ["b%d" % i for i in range(12)]
            pairs = []
            for k in range(6):
                pairs.append((cls(k), {"a%d" % i: k + i for i in range(size)}))
            for step in range(1500):
                o, model = pairs[rng.randrange(len(pairs))]
                name = rng.choice(names)
                kind = rng.randrange(20)
                if kind < 8:
                    self.assertEqual(getattr(o, name, None), model.get(name))
                elif kind < 13:
                    setattr(o, name, step)
                    model[name] = step
                elif kind < 16:
                    if name in model:
                        delattr(o, name)
                        del model[name]
                    else:
                        with self.assertRaises(AttributeError):
                            delattr(o, name)
                elif kind == 16:
                    self.assertEqual(hasattr(o, name), name in model)
                elif kind == 17 and step % 5 == 0:
                    self.assertEqual(list(vars(o).items()), list(model.items()))
                elif kind == 18 and step % 7 == 0:
                    twin = copy.copy(o)
                    self.assertEqual(list(vars(twin).items()), list(model.items()))
                    self.assertIsNot(vars(twin), vars(o))
                elif kind == 19 and step % 3 == 0:
                    pairs[rng.randrange(len(pairs))] = (
                        cls(step), {"a%d" % i: step + i for i in range(size)})
            for o, model in pairs:
                self.assertEqual(list(vars(o).items()), list(model.items()))

    def test_objects_made_in_other_orders(self):
        for size in (31, 64, 70):
            cls = make_class(size)
            cls(0)
            names = ["a%d" % i for i in range(size)]
            for seed in range(4):
                order = names[:]
                random.Random(seed).shuffle(order)
                o = cls.__new__(cls)
                for i, name in enumerate(order):
                    setattr(o, name, i)
                self.assertEqual(list(vars(o)), order)
                self.assertEqual(o.total(), sum(range(size)))

    def test_deleting_the_first_and_the_last(self):
        for size in (31, 40, 64):
            with self.subTest(size):
                cls = make_class(size)
                for _ in range(100):
                    o = cls(1)
                    del o.a0
                    self.assertFalse(hasattr(o, "a0"))
                    self.assertEqual(getattr(o, "a%d" % (size - 1)), size)
                    delattr(o, "a%d" % (size - 1))
                    o.a0 = "again"
                    self.assertEqual(
                        list(vars(o)),
                        ["a%d" % i for i in range(1, size - 1)] + ["a0"])
                    self.assertEqual(o.a30 if size > 31 else o.a29,
                                     31 if size > 31 else 30)

    def test_subclasses_add_their_own(self):
        base = make_class(28, "Base")

        class Child(base):
            def __init__(self, k):
                super().__init__(k)
                self.c0 = self.c1 = self.c2 = self.c3 = k
                self.c4 = [k]

            def own(self):
                return self.c3 + self.c4[0] + self.a27

        for k in range(300):
            self.assertEqual(Child(k).own(), 3 * k + 27)
            self.assertEqual(len(vars(base(k))), 28)

    def test_pickles(self):
        global Many
        Many = make_class(50)
        o = Many(3)
        for protocol in range(pickle.HIGHEST_PROTOCOL + 1):
            twin = pickle.loads(pickle.dumps(o, protocol))
            self.assertEqual(vars(twin), vars(o))
            self.assertEqual(twin.total(), o.total())
            self.assertEqual(twin.bump(), 53)


if __name__ == "__main__":
    unittest.main()
