"""`functools.partial(func, *args)` builds in place.

The exact class's plain construction over a callable that isn't itself a
partial, without placeholders, lays the instance out as the native
`__new__` does; nested partials, placeholders, keywords, subclasses and
errors keep the full constructor.
"""

import functools
import pickle
import unittest
from functools import Placeholder, partial

N = 3000


def f(a, b, c=3):
    return (a, b, c)


class P2(partial):
    pass


class PartialConstructionTests(unittest.TestCase):
    def test_shapes(self):
        for _ in range(N):
            p = partial(f, 1)
            q = partial(p, 2)
            r = partial(f, Placeholder, 5)
            s = partial(f, c=9)
            t = P2(f, 1)
        self.assertEqual((p(2), q(), r(7), s(1, 2), t(2)), ((1, 2, 3),) * 2 + ((7, 5, 3), (1, 2, 9), (1, 2, 3)))
        self.assertIs(p.func, f)
        self.assertEqual((p.args, p.keywords, q.args), ((1,), {}, (1, 2)))
        self.assertIs(type(t), P2)
        self.assertEqual(p.__dict__, {})

    def test_errors_and_pickle(self):
        with self.assertRaises(TypeError):
            partial(1)
        with self.assertRaises(TypeError):
            partial()
        self.assertEqual(pickle.loads(pickle.dumps(partial(max, 1)))(5), 5)


class PartialKeywordConstructionTests(unittest.TestCase):
    def test_keywords_stored(self):
        for _ in range(N):
            p = partial(int, base=2)
            q = partial(f, 1, c=9)
            r = partial(f, b=2, c=3)
        self.assertEqual(p("101"), 5)
        self.assertEqual(p.keywords, {"base": 2})
        self.assertEqual(p.args, ())
        self.assertIs(p.func, int)
        self.assertEqual(q(2), (1, 2, 9))
        self.assertEqual(q.args, (1,))
        self.assertEqual(r(1), (1, 2, 3))
        self.assertEqual(list(r.keywords), ["b", "c"])
        self.assertEqual(repr(q), "functools.partial(%r, 1, c=9)" % (f,))
        self.assertEqual(type(p), partial)

    def test_keywords_are_fresh(self):
        ps = [partial(f, c=i) for i in range(N)]
        ps[0].keywords["c"] = 99
        self.assertEqual(ps[1].keywords, {"c": 1})
        self.assertEqual(ps[0](1, 2), (1, 2, 99))

    def test_nested_and_placeholder(self):
        for _ in range(N):
            p = partial(f, c=1)
            q = partial(p, 2, c=4)
        self.assertIs(q.func, f)
        self.assertEqual(q.keywords, {"c": 4})
        self.assertEqual(q(3), (2, 3, 4))
        with self.assertRaises(TypeError):
            partial(f, c=Placeholder)
        r = partial(f, Placeholder, 2, c=5)
        self.assertEqual(r(1), (1, 2, 5))

    def test_subclass_and_errors(self):
        for _ in range(N):
            p = P2(f, c=1)
        self.assertIs(type(p), P2)
        self.assertEqual(p(1, 2), (1, 2, 1))
        with self.assertRaises(TypeError):
            partial(1, c=2)
        with self.assertRaises(TypeError):
            partial(func=f)
        p = partial(f, c=7)
        self.assertEqual(pickle.loads(pickle.dumps(p))(1, 2), (1, 2, 7))
        self.assertEqual(p.__dict__, {})
        p.attr = 1
        self.assertEqual(p.attr, 1)


if __name__ == "__main__":
    unittest.main()
