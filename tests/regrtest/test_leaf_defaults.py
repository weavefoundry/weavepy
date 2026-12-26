"""A pure-leaf function called without its trailing defaulted parameters
from native callers (`map`, `sorted(key=...)`, `max(key=...)`, a bound
method's callback): the defaults bind, `__defaults__` replaced later
binds the new ones, a mutable default is the same object each call,
keyword-only parameters and `**kwargs` still bind, and every result
matches the general call."""

import unittest


def scale(x, factor=2):
    return x * factor


def pick(x, i=0, j=None):
    return (x, i, j)


def kwo(x, *, k=3):
    return x + k


def kws(x, **kw):
    return (x, len(kw))


def same(x, acc=[]):
    return acc


class C:
    def __init__(self):
        self.d = {"a": 1}

    def get(self, k, default=-1):
        return self.d.get(k, default)


class LeafDefaults(unittest.TestCase):
    def test_native_callers(self):
        xs = list(range(10))
        c = C()
        for i in range(2000):
            r = (list(map(scale, xs)), sorted(xs, key=scale), max(xs, key=pick),
                 list(map(c.get, ["a", "b"])), list(map(kwo, xs[:2])), list(map(kws, xs[:2])))
        self.assertEqual(r, ([2 * x for x in xs], xs, 9, [1, -1], [3, 4], [(0, 0), (1, 0)]))
        accs = set(map(id, map(same, xs)))
        self.assertEqual(len(accs), 1)

    def test_replaced_defaults(self):
        def f(x, y=1):
            return x + y

        out = []
        for i in range(2000):
            out.extend(map(f, [0]))
        f.__defaults__ = (10,)
        for i in range(2000):
            out.extend(map(f, [0]))
        self.assertEqual((out.count(1), out.count(10)), (2000, 2000))


if __name__ == "__main__":
    unittest.main()
