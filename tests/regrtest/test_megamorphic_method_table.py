"""Method loads at sites with more receiver classes than their caches
hold, while the classes come and go, change, and shadow their methods,
in loops long enough for every tier."""

import gc
import unittest

N = 3000


def make_classes(k, tag):
    base = type("Base", (), {"m": lambda self: (tag, "base")})
    out = []
    for i in range(k):
        out.append(type("C%d" % i, (base,), {"m": lambda self, i=i: (tag, i)}))
    return base, out


def call_all(objs, rounds):
    last = None
    for _ in range(rounds):
        last = [o.m() for o in objs]
    return last


class MegamorphicMethodTable(unittest.TestCase):
    def test_classes_freed_and_remade(self):
        # Each generation's classes die before the next is made: an entry
        # for a freed class must never answer for a new one.
        for gen in range(12):
            _, classes = make_classes(20, gen)
            objs = [c() for c in classes]
            self.assertEqual(call_all(objs, N // 20), [(gen, i) for i in range(20)])
            del objs, classes
            gc.collect()

    def test_function_replaced_after_warm(self):
        base, classes = make_classes(20, "x")
        objs = [c() for c in classes]
        call_all(objs, N // 20)
        classes[3].m = lambda self: "new"
        del classes[5].m
        got = call_all(objs, 50)
        self.assertEqual(got[3], "new")
        self.assertEqual(got[5], ("x", "base"))
        base.m = lambda self: "base2"
        self.assertEqual(call_all(objs, 50)[5], "base2")

    def test_instance_shadows_after_warm(self):
        _, classes = make_classes(20, "y")
        objs = [c() for c in classes]
        call_all(objs, N // 20)
        objs[7].m = lambda: "own"
        objs[8].__dict__["m"] = lambda: "dict"
        got = call_all(objs, 50)
        self.assertEqual(got[7], "own")
        self.assertEqual(got[8], "dict")
        del objs[7].m
        self.assertEqual(call_all(objs, 50)[7], ("y", 7))

    def test_class_reassigned(self):
        _, classes = make_classes(20, "z")
        objs = [c() for c in classes]
        call_all(objs, N // 20)
        objs[0].__class__ = classes[1]
        self.assertEqual(call_all(objs, 50)[0], ("z", 1))

    def test_non_function_class_values(self):
        _, classes = make_classes(20, "w")
        objs = [c() for c in classes]
        call_all(objs, N // 20)
        classes[2].m = staticmethod(lambda: "static")
        classes[4].m = classmethod(lambda cls: cls.__name__)
        classes[6].m = len
        objs[6] = classes[6]()
        with self.assertRaises(TypeError):
            call_all(objs, 1)
        classes[6].m = lambda self: "back"
        got = call_all(objs, 50)
        self.assertEqual((got[2], got[4], got[6]), ("static", "C4", "back"))

    def test_finalizers_and_counts(self):
        class Probe:
            died = 0

            def __del__(self):
                Probe.died += 1

        _, classes = make_classes(20, "p")
        for c in classes:
            c.make = lambda self: Probe()
        objs = [c() for c in classes]
        for _ in range(N // 20):
            for o in objs:
                o.make()
        self.assertEqual(Probe.died, (N // 20) * 20)


if __name__ == "__main__":
    unittest.main()
