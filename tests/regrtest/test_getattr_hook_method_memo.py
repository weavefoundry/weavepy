"""A method call through a class's `__getattr__` (a wrapper delegating
`w.count(x)` to its target) in a hot loop, after the load has settled:
an instance that gains its own attribute of the name, a class that gains
the method, a hook replaced or removed, another instance of the class
with its own entry, and a target of another type. Each call matches
CPython."""
import unittest

ROUNDS = 3000


def make():
    class Wrap:
        def __init__(self, target):
            self._t = target

        def __getattr__(self, name):
            return getattr(self._t, name)
    return Wrap


def calls(ws):
    out = []
    for w in ws:
        out.append(w.count(2))
    return out


def warm(ws):
    r = None
    for _ in range(ROUNDS):
        r = calls(ws)
    return r


class HookMethodMemo(unittest.TestCase):
    def test_delegates(self):
        Wrap = make()
        ws = [Wrap([1, 2, 2]), Wrap((2,)), Wrap(range(3))]
        self.assertEqual(warm(ws), [2, 1, 1])

    def test_instance_gains_the_name(self):
        Wrap = make()
        ws = [Wrap([2, 2]), Wrap([2])]
        self.assertEqual(warm(ws), [2, 1])
        ws[1].count = lambda x: "own"
        self.assertEqual(warm(ws), [2, "own"])
        del ws[1].count
        self.assertEqual(warm(ws), [2, 1])

    def test_class_gains_the_method(self):
        Wrap = make()
        ws = [Wrap([2, 2])]
        self.assertEqual(warm(ws), [2])
        Wrap.count = lambda self, x: "class"
        self.assertEqual(warm(ws), ["class"])
        del Wrap.count
        self.assertEqual(warm(ws), [2])

    def test_hook_replaced_and_removed(self):
        Wrap = make()
        ws = [Wrap([2, 2])]
        self.assertEqual(warm(ws), [2])
        Wrap.__getattr__ = lambda self, name: (lambda x: name)
        self.assertEqual(warm(ws), ["count"])
        del Wrap.__getattr__
        with self.assertRaises(AttributeError):
            warm(ws)

    def test_target_changes(self):
        Wrap = make()
        w = Wrap([2, 2])
        self.assertEqual(warm([w]), [2])
        w._t = {2: 0}
        with self.assertRaises(AttributeError):
            warm([w])
        w._t = (2, 2, 2)
        self.assertEqual(warm([w]), [3])

    def test_instance_dict_replaced(self):
        Wrap = make()
        w = Wrap([2])
        self.assertEqual(warm([w]), [1])
        w.__dict__ = {"_t": [2, 2], "count": lambda x: "dict"}
        self.assertEqual(warm([w]), ["dict"])


if __name__ == "__main__":
    unittest.main()
